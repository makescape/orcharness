"""Use the pinned FreeHand agent with Harbor's explicit effort capability."""

import hashlib
import inspect
import os
from pathlib import Path

from freehand.integrations.harbor import FreehandAgent

from bench_results import FREEHAND_PAYLOAD, FREEHAND_REV

ADAPTER_SHA256 = "c1a8980749d4008e932c987577d434bb198c776981139f07b3b261a2b7edbb66"


class FreehandWitnessAgent(FreehandAgent):
    # Harbor 0.25 rejects --ak reasoning_effort until the adapter declares it.
    # The pinned adapter already reads the option and passes it to its runtime.
    capabilities = FreehandAgent.capabilities.model_copy(update={"reasoning_effort": True})

    def __init__(self, *args, extra_env=None, **kwargs):
        if extra_env or any(os.environ.get(key) for key in ("OPENAI_API_KEY", "ANTHROPIC_API_KEY",
                                                           "CLAUDE_CODE_OAUTH_TOKEN")):
            raise ValueError("the FreeHand witness must run without an API credential or agent environment")
        if kwargs.get("auth") != "none" or kwargs.get("provider") != "openai-responses":
            raise ValueError("the FreeHand witness requires a credential-free Responses relay")
        adapter = Path(inspect.getfile(FreehandAgent))
        package = adapter.parents[1]
        checksums = {package / name.replace("src/", "runtime/", 1): sha for name, sha in FREEHAND_PAYLOAD.items()}
        checksums[adapter] = ADAPTER_SHA256
        if any(hashlib.sha256(path.read_bytes()).hexdigest() != sha for path, sha in checksums.items()):
            raise ValueError(f"the FreeHand witness does not match {FREEHAND_REV}")
        super().__init__(*args, extra_env=extra_env, **kwargs)
