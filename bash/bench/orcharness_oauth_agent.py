"""orcharness-kernel arm on the operator's subscription, the real token kept on the host (PRD 05).

    ORCHARNESS_BASH_FAKE_TOKEN=sk-ant-oat01-<random> ORCHARNESS_BASH_PROXY_AUTH=<user>:<password> \\
    ORCHARNESS_BASH_RELAY_CA=<ca.pem of bench/oauth_relay.py> \\
    PYTHONPATH=bench:<tbench/ of orcharness-kernel at the pinned commit> harbor run ... \\
        -a orcharness_oauth_agent:OrcharnessOauthAgent --ak engine=claude --ak claude_auth=oauth \\
        --ak relay=8788 ...

The pinned adapter (`TermorcharnessAgent`, unchanged) runs Claude Code inside the task
container and gives it `CLAUDE_CODE_OAUTH_TOKEN` through the exec's environment. Here that
token is a fake one (the `sk-ant-oat01-` prefix passes the adapter's check), and the same
exec gets `HTTPS_PROXY` (bench/oauth_relay.py on the host, through the container's default
gateway, with the relay's proxy credential) and `NODE_EXTRA_CA_CERTS` (the session CA,
uploaded at install). The relay swaps the fake token for the real one towards
api.anthropic.com only. orcharness-kernel does not remove these two variables
(engine_env.rs). Neither the real token nor an API key may be in this process's environment
or in the agent's `--ae`: this agent refuses to be built if one is, before Harbor starts the
trial's environment.
"""

import os
from pathlib import Path, PurePosixPath

from orcharness_bash_agent import secrets_given
from termorcharness_agent import TermorcharnessAgent

OAUTH_ENV = "CLAUDE_CODE_OAUTH_TOKEN"
API_KEY_ENV = "ANTHROPIC_API_KEY"
FAKE_ENV = "ORCHARNESS_BASH_FAKE_TOKEN"
AUTH_ENV = "ORCHARNESS_BASH_PROXY_AUTH"
CA_ENV = "ORCHARNESS_BASH_RELAY_CA"
REMOTE_CA = PurePosixPath("/installed-agent/oauth-relay-ca.pem")


def gateway(route: str) -> str | None:
    """The default gateway of a /proc/net/route table (little-endian hex), dotted."""
    for line in route.splitlines()[1:]:
        fields = line.split()
        if len(fields) > 2 and fields[1] == "00000000":
            return ".".join(str(int(fields[2][i:i + 2], 16)) for i in (6, 4, 2, 0))
    return None


class OrcharnessOauthAgent(TermorcharnessAgent):
    def __init__(self, *args, relay: int | str | None = None, **kwargs):
        # Here, not in `install`: Harbor builds the agent before it starts the trial's environment.
        if found := secrets_given(kwargs.get("extra_env")):
            raise RuntimeError(f"orcharness oauth agent: {', '.join(found)} is set; only oauth_relay.py may hold it")
        super().__init__(*args, **kwargs)
        # Harbor decodes `--ak` values as JSON: `relay=8788` arrives as an int.
        relay = "" if relay is None else str(relay)
        host, _, port = relay.rpartition(":")
        if not port.isdigit() or not all(c.isalnum() or c in ".-" for c in host):
            raise ValueError("orcharness oauth agent: --ak relay=<port> or <host>:<port> of bench/oauth_relay.py")
        self.relay_host, self.relay_port = host, port

    def _get_env(self, key):
        """The adapter reads its credential here: it gets the fake token, and no API key."""
        if key == OAUTH_ENV:
            return os.environ.get(FAKE_ENV)
        if key == API_KEY_ENV:
            return None
        return super()._get_env(key)

    async def install(self, environment) -> None:
        fake, auth, ca = (os.environ.get(n, "") for n in (FAKE_ENV, AUTH_ENV, CA_ENV))
        if not fake or ":" not in auth or not Path(ca).is_file():
            raise RuntimeError(f"orcharness oauth agent: {FAKE_ENV}, {AUTH_ENV} and {CA_ENV} are required")
        await super().install(environment)
        await environment.upload_file(Path(ca), str(REMOTE_CA))
        await self.exec_as_root(environment, command=f"chmod 644 {REMOTE_CA}")
        host = self.relay_host
        if not host:
            route = await environment.exec(command="cat /proc/net/route")
            host = gateway(route.stdout or "")
            if not host:
                raise RuntimeError("orcharness oauth agent: no default route to reach the OAuth relay")
        self._relay_env = {
            "HTTPS_PROXY": f"http://{auth}@{host}:{self.relay_port}",
            "NODE_EXTRA_CA_CERTS": str(REMOTE_CA),
        }

    async def exec_as_agent(self, environment, command, env=None, **kwargs):
        """The exec that carries the (fake) token also gets the relay."""
        if env and OAUTH_ENV in env:
            env = {**env, **self._relay_env}
        return await super().exec_as_agent(environment, command=command, env=env, **kwargs)
