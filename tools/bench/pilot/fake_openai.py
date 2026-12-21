"""Fake OpenAI-compatible endpoint for the pilot's dry run of the Pi arm: `/v1/chat/completions` (streamed) and
the ChatGPT usage endpoint the runner reads the quota from (`/backend-api/wham/usage`).

No model and no network beyond the loopback; one server per Pi run. Each prompt gets two `bash` calls that take a
moment (so the planned Stop finds a tool running), then, when the conversation still holds the task, one `write`
call per file of the case's reference solution (read here from `PILOT_DRY_REFERENCE`, outside Pi's sandbox), then
a short answer. A `continue` without the task before it (a session that lost its context) gets no work done.
Every response reports usage, the prompt already sent counted as cached. `FAKE_FAIL=1` refuses every request
(HTTP 400), for the error path. The usage endpoint reports the share written in `FAKE_QUOTA_FILE` (30 without
it), so the runner's quota stop can be played.

Run: python3 -I fake_openai.py   (prints the port on its first line, then serves until killed)
"""
import json
import os
import pathlib
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

LOCK = threading.Lock()
SEEN = {"prompt": 0}
REFERENCE = pathlib.Path(os.environ.get("PILOT_DRY_REFERENCE", "/nonexistent"))
FILES = sorted(str(p.relative_to(REFERENCE)) for p in REFERENCE.rglob("*") if p.is_file()) if REFERENCE.is_dir() else []


def text_of(message):
    content = message.get("content")
    if isinstance(content, list):
        return " ".join(part.get("text", "") for part in content if isinstance(part, dict))
    return content or ""


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def answer(self, status, body, kind="application/json"):
        self.send_response(status)
        self.send_header("Content-Type", kind)
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        if self.path.endswith("/wham/usage"):
            quota = pathlib.Path(os.environ.get("FAKE_QUOTA_FILE", "/nonexistent"))
            used = float(quota.read_text()) if quota.is_file() else 30
            usage = {"rate_limit": {"primary_window": {"used_percent": 12}, "secondary_window": {"used_percent": used}}}
            return self.answer(200, json.dumps(usage).encode())
        self.answer(404, b"{}")

    def do_POST(self):
        body = self.rfile.read(int(self.headers.get("Content-Length", 0)))
        if os.environ.get("FAKE_FAIL") == "1":
            return self.answer(400, json.dumps({"error": {"message": "fake refusal", "type": "invalid_request_error"}}).encode())
        request = json.loads(body)
        messages = request.get("messages", [])
        users = [i for i, m in enumerate(messages) if m.get("role") == "user"]
        last_user = users[-1] if users else 0
        step = sum(1 for m in messages[last_user:] if m.get("role") == "tool")
        task_known = any(text_of(messages[i]).strip() != "continue" for i in users)
        prompt = max(1, len(body) // 4)
        with LOCK:
            cached = min(SEEN["prompt"], prompt) // 64 * 64
            SEEN["prompt"] = prompt
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()

        def chunk(delta, finish=None, usage=None):
            data = {"id": "fake", "object": "chat.completion.chunk", "model": request.get("model", "fake"),
                    "choices": [] if usage else [{"index": 0, "delta": delta, "finish_reason": finish}]}
            if usage:
                data["usage"] = usage
            self.wfile.write(f"data: {json.dumps(data)}\n\n".encode())
            self.wfile.flush()

        def call(name, arguments):
            chunk({"role": "assistant", "tool_calls": [{"index": 0, "id": f"call_{step}", "type": "function",
                   "function": {"name": name, "arguments": json.dumps(arguments)}}]})
            chunk({}, "tool_calls")

        if not task_known:
            chunk({"role": "assistant", "content": "Nothing to continue."})
            chunk({}, "stop")
        elif step < 2:
            call("bash", {"command": f"sleep 0.5; echo step {step + 1}"})
        elif step - 2 < len(FILES):
            name = FILES[step - 2]
            call("write", {"path": name, "content": (REFERENCE / name).read_text()})
        else:
            chunk({"role": "assistant", "content": "Done."})
            chunk({}, "stop")
        chunk({}, usage={"prompt_tokens": prompt, "completion_tokens": 40, "total_tokens": prompt + 40,
                         "prompt_tokens_details": {"cached_tokens": cached}})
        self.wfile.write(b"data: [DONE]\n\n")
        self.wfile.flush()


def exit_with_parent():
    """Ends the server once its standard input, a pipe the pilot holds, closes: the pilot ended, however it ended."""
    sys.stdin.buffer.read()
    os._exit(0)


if __name__ == "__main__":
    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    print(server.server_address[1], flush=True)
    sys.stdout.close()
    threading.Thread(target=exit_with_parent, daemon=True).start()
    server.serve_forever()
