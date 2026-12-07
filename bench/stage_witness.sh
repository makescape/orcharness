#!/usr/bin/env bash
# Stage the two local software fixtures as a shared Harbor dataset.
set -euo pipefail

if [ "$#" -ne 1 ]; then
  printf 'Usage: %s NEW_DIRECTORY\n' "$0" >&2
  exit 2
fi

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
mkdir -- "$1"
out=$(cd "$1" && pwd)

for task in t01-bugfix-stats t03-csv-summary; do
  fixture="$here/local/tasks/$task"
  dir="$out/$task"
  mkdir -p "$dir/environment" "$dir/tests"
  cp "$fixture/task.md" "$dir/instruction.md"
  cp "$fixture/setup.sh" "$dir/environment/setup.sh"
  cp "$fixture/setup.sh" "$fixture/verify.sh" "$dir/tests/"
  if [ -f "$fixture/hidden_test.py" ]; then
    cp "$fixture/hidden_test.py" "$dir/tests/"
  fi
  cat > "$dir/task.toml" <<'TOML'
schema_version = "1.4"

[agent]
timeout_sec = 600.0

[verifier]
timeout_sec = 120.0
TOML
  cat > "$dir/environment/Dockerfile" <<'DOCKER'
FROM python:3.12-slim
WORKDIR /app
COPY setup.sh /tmp/setup.sh
RUN bash /tmp/setup.sh /app && rm /tmp/setup.sh
DOCKER
  cat > "$dir/tests/test.sh" <<'SH'
#!/usr/bin/env bash
set -eu
reward_dir=/logs/verifier
mkdir -p "$reward_dir"
echo 0 > "$reward_dir/reward.txt"
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
if bash "$here/verify.sh" /app; then
  echo 1 > "$reward_dir/reward.txt"
fi
SH
  chmod 755 "$dir/tests/test.sh"
done
