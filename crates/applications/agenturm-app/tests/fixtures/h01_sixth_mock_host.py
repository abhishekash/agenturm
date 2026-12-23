#!/usr/bin/env python3
"""Fallback plugin-host relay for local H01 tests without compiled host binary.

When AGENTURM_RUNTIME_PLUGIN_HOST is configured the suite uses the real
agenturm-plugin-host binary. Otherwise this script runs the same synthetic
sixth adapter protocol directly so the configured registration path is still
qualified.
"""

import runpy
from pathlib import Path

ADAPTER = Path(__file__).with_name("h01_sixth_adapter.py")

if __name__ == "__main__":
    runpy.run_path(str(ADAPTER), run_name="__main__")
