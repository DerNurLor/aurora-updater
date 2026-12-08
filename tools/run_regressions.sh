#!/usr/bin/env bash
set -Eeuo pipefail
export PYTHONDONTWRITEBYTECODE=1
cd -- "$(dirname -- "$0")/.."
TMP=$(mktemp -d)
trap 'rm -rf -- "$TMP"' EXIT
python3 tests/test_lifetime.py src/lifetime_session.py
python3 tests/test_auth.py src/auth_session.py
python3 src/resource_governor.py --self-test
python3 tests/test_engine.py engine/engine-v2.py
python3 - "$TMP/native-panel.py" <<'PY'
import sys
from pathlib import Path
s=Path('src/quick.rs').read_text(); marker='const NATIVE_PANEL: &str = r####"'
if s.count(marker)!=1: raise SystemExit('Native panel marker mismatch')
body=s.split(marker,1)[1].split('"####;',1)[0]
compile(body,'native-panel','exec'); Path(sys.argv[1]).write_text(body)
PY
python3 "$TMP/native-panel.py" --self-test
python3 tests/test_v34.py

python3 tests/test_build_locale.py
python3 tests/test_v35.py
python3 tests/test_deployment_v35.py
