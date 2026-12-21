//! A new QuickJS heap per tool call. No module loader or OS bindings. A pending
//! Bash request crosses the boundary as data, outside JavaScript execution.
use rquickjs::{Array, CatchResultExt, Context, Ctx, Error, Function, Promise, Runtime, Value};
use std::cell::Cell;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

const MEMORY: usize = 48 * 1024 * 1024;
const JS_TIME_LIMIT: Duration = Duration::from_secs(2);

// Compile the user body separately. The program can see only the bash argument
// and language intrinsics. Neither the pending request nor its resolver is global.
const DRIVER: &str = r#"(source => {
    const AsyncFunction = Object.getPrototypeOf(async () => {}).constructor;
    const run = new AsyncFunction("bash", '"use strict";\n' + source);
    const Pending = Promise;
    let request = null;
    function bash(command, seconds) {
        if (request) throw new Error("Await each bash call before the next one");
        return new Pending(resolve => { request = [command, seconds, resolve]; });
    }
    return [run(bash), () => {
        const next = request;
        request = null;
        return next;
    }];
})"#;

type Call<'a> = dyn FnMut(&str, Option<u64>) -> Result<serde_json::Value, String> + 'a;

pub(super) fn evaluate(
    source: &str,
    stop: Option<&Path>,
    call: &mut Call<'_>,
) -> Result<serde_json::Value, String> {
    evaluate_for(source, stop, call, JS_TIME_LIMIT)
}

fn evaluate_for(
    source: &str,
    stop: Option<&Path>,
    call: &mut Call<'_>,
    window: Duration,
) -> Result<serde_json::Value, String> {
    let runtime = Runtime::new().map_err(|e| e.to_string())?;
    runtime.set_memory_limit(MEMORY);
    runtime.set_max_stack_size(256 * 1024);
    let until = Rc::new(Cell::new(Instant::now() + window));
    let deadline = until.clone();
    let stop_file = stop.map(Path::to_owned);
    runtime.set_interrupt_handler(Some(Box::new(move || {
        Instant::now() >= deadline.get() || stop_file.as_ref().is_some_and(|p| p.exists())
    })));
    let context = Context::full(&runtime).map_err(|e| e.to_string())?;
    let check = || {
        if stop.is_some_and(Path::exists) {
            Err("Code Mode stopped".to_string())
        } else if Instant::now() >= until.get() {
            Err("Code Mode JavaScript time limit reached".to_string())
        } else {
            Ok(())
        }
    };
    check()?;
    let reply = context.with(|ctx| {
        let mut run = || -> rquickjs::Result<serde_json::Value> {
            let start: Function = ctx.eval(DRIVER)?;
            let driver: Array = start.call((source,))?;
            let done: Promise = driver.get(0)?;
            let take: Function = driver.get(1)?;
            loop {
                match done.finish::<Value>() {
                    Ok(value) => {
                        if !take.call::<_, Value>(())?.is_null() {
                            return Err(message(&ctx, "Await each bash call"));
                        }
                        if let Some(text) = value.as_string() {
                            return Ok(serde_json::Value::String(text.to_string()?));
                        }
                        let text = ctx
                            .json_stringify(value)?
                            .ok_or_else(|| message(&ctx, "Return a string or JSON value"))?
                            .to_string()?;
                        if text.len() > crate::bash::MAX_OUTPUT_BYTES {
                            return Err(message(&ctx, "Return a smaller JSON value"));
                        }
                        return serde_json::from_str(&text)
                            .map_err(|_| message(&ctx, "Return a simpler JSON value"));
                    }
                    Err(Error::WouldBlock) => {
                        let request: Option<Array> = take.call(())?;
                        let request = request
                            .ok_or_else(|| message(&ctx, "Unresolved promise in Code Mode"))?;
                        let command: String = request.get(0)?;
                        let delay: Value = request.get(1)?;
                        let seconds = if delay.is_undefined() {
                            None
                        } else {
                            let number = delay
                                .as_number()
                                .filter(|n| *n >= 1.0 && *n <= u32::MAX as f64 && n.fract() == 0.0)
                                .ok_or_else(|| {
                                    message(&ctx, "Bash delay must be positive whole seconds")
                                })?;
                            Some(number as u64)
                        };
                        let resolve: Function = request.get(2)?;
                        check().map_err(|e| message(&ctx, &e))?;
                        let before = Instant::now();
                        let result = call(&command, seconds).map_err(|e| message(&ctx, &e))?;
                        // Only sandbox time is excluded. Its own deadline still applies.
                        until.set(until.get() + before.elapsed());
                        check().map_err(|e| message(&ctx, &e))?;
                        let data = ctx.json_parse(result.to_string())?;
                        resolve.call::<_, ()>((data,))?;
                    }
                    Err(error) => return Err(error),
                }
            }
        };
        run().catch(&ctx).map_err(|e| format!("JavaScript: {e}"))
    });
    check()?;
    reply
}

fn message(ctx: &Ctx<'_>, text: &str) -> Error {
    rquickjs::Exception::throw_message(ctx, text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_mode_has_fresh_heaps_without_host_bindings() {
        let never = &mut |_: &str, _: Option<u64>| panic!("no command expected");
        let first = evaluate("globalThis.saved=42; return [typeof process,typeof Bun,typeof fetch,typeof require,typeof os,typeof std]", None, never).unwrap();
        assert_eq!(first, serde_json::to_value(["undefined"; 6]).unwrap());
        assert_eq!(
            evaluate("return typeof saved", None, never).unwrap(),
            "undefined"
        );
        assert!(evaluate("return await import('fs')", None, never).is_err());
    }

    #[test]
    fn code_mode_interrupts_javascript_and_limits_the_heap() {
        let never = &mut |_: &str, _: Option<u64>| panic!("no command expected");
        let result = evaluate_for("while(true){}", None, never, Duration::from_millis(30));
        assert!(result.unwrap_err().contains("time limit"));
        assert!(
            evaluate(
                "return new Uint8Array(64 * 1024 * 1024).length",
                None,
                never
            )
            .is_err()
        );
        assert!(evaluate("return await new Promise(() => {})", None, never).is_err());
        assert!(
            evaluate("return 1", Some(Path::new("/dev/null")), never)
                .unwrap_err()
                .contains("stopped")
        );
    }

    #[test]
    fn code_mode_rejects_unawaited_requests_and_malformed_programs() {
        for source in [
            "bash('unused'); return 'ok'",
            "return (",
            "return await bash('unused', -1)",
            "return await bash('unused', 1.5)",
            "await bash('one'); await bash('two'); throw 'bad'",
        ] {
            let mut calls = Vec::new();
            let result = evaluate(source, None, &mut |command, _| {
                calls.push(command.to_owned());
                Ok(serde_json::json!({}))
            });
            assert!(result.is_err());
            if source.starts_with("await") {
                assert_eq!(calls, ["one", "two"]);
            } else {
                assert!(calls.is_empty());
            }
        }
    }
}
