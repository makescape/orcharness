"""Run the pinned FreeHand runtime in a fresh container for harness v2."""
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import shutil
import subprocess
from urllib.parse import urlsplit
import uuid

BENCH = Path(os.environ.get("HV2_LEAN_REPO", Path(__file__).resolve().parents[4] / "orcharness-bash")) / "bench"
spec = importlib.util.spec_from_file_location("bench_results", BENCH / "bench_results.py")
if spec is None or spec.loader is None:
    raise ImportError("cannot load benchmark accounting")
results = importlib.util.module_from_spec(spec)
spec.loader.exec_module(results)


def prepare(args):
    if not args.freehand_source:
        raise ValueError("--freehand-source is required")
    checkout = Path(args.freehand_source).resolve()
    src = checkout / "src/freehand"
    payload = {
        name: src / name.replace("src/", "runtime/", 1)
        for name in results.FREEHAND_PAYLOAD
    }
    for name, path in payload.items():
        if not path.is_file() or hashlib.sha256(path.read_bytes()).hexdigest() != results.FREEHAND_PAYLOAD[name]:
            raise ValueError(f"{name}: FreeHand source does not match {results.FREEHAND_REV}")
    if args.freehand_chatgpt:
        if args.dry_run or args.freehand_network or args.freehand_relay:
            raise ValueError("--freehand-chatgpt is for real runs using the local FreeHand login")
        return payload, None, None, None
    image = subprocess.check_output(
        ["docker", "image", "inspect", "--format", "{{.Id}}", args.freehand_image], text=True,
    ).strip()
    if args.dry_run:
        return payload, image, "none", "http://127.0.0.1:8080/v1"
    relay, network = args.freehand_relay, args.freehand_network
    endpoint = urlsplit(relay or "")
    if (endpoint.scheme not in {"http", "https"} or not endpoint.hostname or endpoint.username is not None
            or endpoint.path != "/v1" or endpoint.query or endpoint.fragment or not network):
        raise ValueError("configure --freehand-relay and --freehand-network for the isolated Responses relay")
    isolated = subprocess.check_output(
        ["docker", "network", "inspect", "--format", "{{.Driver}} {{.Internal}}", network], text=True,
    ).strip()
    if isolated != "bridge true":
        raise ValueError("FreeHand requires an internal Docker bridge dedicated to the Responses relay")
    return payload, image, network, relay


def play(rd, work, prompt_file, args, setup, fake, run_session):
    payload, image, network, endpoint = setup
    rd, work = Path(rd), Path(work)
    runtime = rd / "freehand"
    session = runtime / "session"
    session.mkdir(parents=True)
    for name, path in payload.items():
        target = session / name
        target.parent.mkdir(exist_ok=True)
        shutil.copyfile(path, target)
    shutil.copyfile(prompt_file, session / "task.md")
    if args.freehand_chatgpt:
        tool_path = rd / "tool-path"
        tool_path.mkdir()
        wrapper = tool_path / "bash"
        wrapper.write_text("""#!/usr/bin/python3 -I
import os
from pathlib import Path
work = Path(os.getcwd())
session = Path(os.environ["FREEHAND_SESSION"])
args = ["/usr/bin/bwrap", "--unshare-all", "--die-with-parent", "--clearenv",
        "--setenv", "PATH", "/usr/bin:/bin", "--setenv", "HOME", "/tmp",
        "--setenv", "LANG", "C.UTF-8", "--setenv", "FREEHAND_SESSION", str(session),
        "--ro-bind", "/usr", "/usr", "--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp"]
for system in ("/bin", "/sbin", "/lib", "/lib64", "/lib32"):
    if os.path.islink(system):
        args += ["--symlink", os.readlink(system), system]
    elif os.path.isdir(system):
        args += ["--ro-bind", system, system]
args += ["--bind", str(work), str(work), "--ro-bind", str(session), str(session)]
transcript = session / "transcript.json"
if transcript.is_file() and not transcript.is_symlink():
    args += ["--bind", str(transcript), str(transcript)]
args += ["--chdir", str(work), "/bin/bash", *os.sys.argv[1:]]
os.execv(args[0], args)
""")
        wrapper.chmod(0o700)
        config = dict(model=args.codex_model, reasoning_effort=args.effort, auth="chatgpt",
                      provider="openai-responses", workdir=str(work), max_turns=args.max_turns,
                      max_cost_usd=args.budget_usd, bash_timeout_s=args.cell_timeout or 60,
                      unbounded_connection_retries=False)
        (session / "config.json").write_text(json.dumps(config))
        env = {key: os.environ[key] for key in ("HOME", "FREEHAND_HOME", "LANG") if key in os.environ}
        env.update(PATH=f"{tool_path}:/usr/bin:/bin", FREEHAND_SESSION=str(session))
        cmd = ["/usr/bin/python3", "-I", "-B", str(session / "src/agent.py")]
        rc, wall, timed_out = run_session(cmd, str(rd), env, args.timeout, rd / "stdout.txt", rd / "stderr.txt")
    else:
        config = dict(model=args.codex_model, reasoning_effort=args.effort, auth="none", provider="openai-responses",
                      api_base=endpoint, stream=False, prompt_cache_key=False, workdir="/app", max_turns=args.max_turns,
                      bash_timeout_s=args.cell_timeout or 60, unbounded_connection_retries=False)
        (session / "config.json").write_text(json.dumps(config))
        # The worktree and runtime are separate mounts. No source checkout, home, grader or credentials are mounted.
        name = "hv2-freehand-" + uuid.uuid4().hex
        cmd = ["docker", "run", "--rm", "--pull=never", "--name", name, "--network", network,
               "--cap-drop=ALL", "--security-opt=no-new-privileges", "--user", f"{os.getuid()}:{os.getgid()}",
               "-e", "HOME=/tmp", "-e", "FREEHAND_SESSION=/freehand/session",
               "-v", f"{runtime}:/freehand", "-v", f"{session / 'src'}:/freehand/session/src:ro",
               "-v", f"{work}:/app"]
        if fake:
            mock = Path(__file__).with_name("freehand_mock.py")
            (session / "fixture.tar.gz").write_bytes(fake["payload"])
            (session / "probe.json").write_text(json.dumps(fake["private_paths"]))
            cmd += ["-v", f"{mock}:/mock.py:ro", image, "python3", "/mock.py"]
        else:
            cmd += [image, "bash", "/freehand/session/src/run.sh"]
        try:
            rc, wall, timed_out = run_session(cmd, str(rd), os.environ, args.timeout, rd / "stdout.txt", rd / "stderr.txt")
        finally:
            subprocess.run(["docker", "rm", "-f", name], capture_output=True, check=False)

    # Read only regular artifacts inside the session after the container is gone.
    def artifact(relative):
        path = (session / relative).resolve()
        return path if path.is_relative_to(session) and path.is_file() else None

    journal = artifact("log/journal.jsonl")
    meta_file = artifact(".state/meta.json")
    meta = json.loads(meta_file.read_text()) if meta_file else {}
    records = results.read_jsonl(journal) if journal else []
    calls = [r for r in records if r.get("kind") == "model_call"]
    metrics = results.freehand_usage(calls, meta)
    metrics.update(rc=rc, wall_s=round(wall, 1), timed_out=timed_out,
                   command=cmd, claude_bin=None, requests=meta.get("model_calls"), tool_calls=meta.get("tool_calls"),
                   stop=meta.get("status"), cost_usd=meta.get("cost_usd") if args.freehand_chatgpt else None, freehand_revision=results.FREEHAND_REV,
                   transport="chatgpt-responses" if args.freehand_chatgpt else "openai-responses", infrastructure_error=None if meta else "missing FreeHand metadata")
    trace = [str(p) for p in (journal, artifact("mock.log"), artifact("log/stderr.log")) if p]
    return metrics, str(work), trace
