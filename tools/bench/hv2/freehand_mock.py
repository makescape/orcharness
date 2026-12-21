"""Offline Responses fixture. The real runtime receives two controlled replies."""
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
from pathlib import Path
import subprocess
from threading import Thread

calls = []


class Responses(BaseHTTPRequestHandler):
    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        assert self.path == "/v1/responses"
        config = json.loads(Path("/freehand/session/config.json").read_text())
        assert request["model"] == config["model"]
        assert request["reasoning"]["effort"] == config["reasoning_effort"]
        assert self.headers.get("Authorization") is None
        calls.append(request["model"])
        if len(calls) == 1:
            hidden = json.loads(Path("/freehand/session/probe.json").read_text())
            assert not any(Path(path).exists() for path in hidden)
            output = [{"type": "function_call", "name": "bash", "call_id": "fixture",
                       "arguments": json.dumps({"command": "tar -xzf /freehand/session/fixture.tar.gz && echo clone_visible=False"})}]
        else:
            assert any(item.get("type") == "function_call_output" and "clone_visible=False" in item.get("output", "")
                       for item in request["input"])
            output = [{"type": "message", "role": "assistant", "status": "completed",
                       "content": [{"type": "output_text", "text": "Fixture complete."}]}]
        body = json.dumps(dict(id=f"fixture-{len(calls)}", status="completed", model=request["model"], output=output,
                               usage=dict(input_tokens=50, output_tokens=10, input_tokens_details=dict(cached_tokens=5))))
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(body.encode())


if __name__ == "__main__":
    with HTTPServer(("127.0.0.1", 8080), Responses) as server:
        Thread(target=server.serve_forever, daemon=True).start()
        run = subprocess.run(["bash", "/freehand/session/src/run.sh"], check=False)
    if run.returncode == 0 and len(calls) == 2:
        Path("/freehand/session/mock.log").write_text("clone_visible=False\n")
    raise SystemExit(run.returncode or (0 if len(calls) == 2 else 1))
