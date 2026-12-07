#!/usr/bin/env bash
# Play the software-only FreeHand witness through a credential-free Responses relay.
set -euo pipefail

if [ "$#" -ne 1 ]; then
  printf 'Usage: %s NEW_DIRECTORY\n' "$0" >&2
  exit 2
fi

: "${WITNESS_MODEL:?Set WITNESS_MODEL to the relay model, with the Harbor provider prefix}"
: "${WITNESS_EFFORT:?Set WITNESS_EFFORT to the model reasoning effort}"
: "${FREEHAND_PROXY_BASE:?Set FREEHAND_PROXY_BASE to the isolated host relay ending in /v1}"

python3 -I -B - <<'PY'
import os
import sys
from urllib.parse import urlsplit

url = urlsplit(os.environ["FREEHAND_PROXY_BASE"])
if (url.scheme not in ("https", "http") or not url.hostname or url.username is not None
        or url.path != "/v1" or url.query or url.fragment):
    sys.exit("FREEHAND_PROXY_BASE must be an HTTP(S) URL ending in /v1, without credentials or parameters")
PY

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
mkdir -- "$1"
out=$(cd "$1" && pwd)
bash "$here/stage_witness.sh" "$out/tasks"

exec env -i HOME="$HOME" PATH="$PATH" PYTHONPATH="$here" uv run --no-project --python 3.12 \
  --with "harbor==0.25.0" \
  --with "freehand-ai @ git+https://github.com/microsoft/FreeHand@608160a91accf4c7c445c4a6c0e793cf3388a59a" \
  harbor run -p "$out/tasks" -a freehand_witness_agent:FreehandWitnessAgent \
  -m "$WITNESS_MODEL" -k 1 -n 1 -o "$out/jobs" --job-name freehand \
  --ak provider=openai-responses --ak auth=none --ak "api_base=$FREEHAND_PROXY_BASE" \
  --ak "reasoning_effort=$WITNESS_EFFORT" --ak "unbounded_connection_retries=false"
