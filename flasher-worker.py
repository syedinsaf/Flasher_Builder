#!/usr/bin/env python3
"""Console worker bundled beside the GUI; no system Python or shell is needed."""
import os
from pathlib import Path
import signal
import subprocess
import sys
from flasher_builder.backend import ROOT, main
from flasher_builder.host import configure_path


def _native_worker():
    suffix = '.exe' if sys.platform == 'win32' else ''
    for candidate in (
        ROOT / ('FlasherBuilderWorker' + suffix),
        ROOT / 'tools/flasher-worker/target/release' / ('FlasherBuilderWorker' + suffix),
    ):
        if candidate.is_file():
            return candidate
    return None


if __name__ == '__main__':
    if (
        'scripts.materialize_bloat' not in sys.modules
        and os.environ.get('FLASHER_PYTHON_WORKER') != '1'
    ):
        native = _native_worker()
        if native is not None:
            sys.exit(subprocess.call([str(native)] + sys.argv[1:]))
    configure_path(ROOT)
    if sys.stdout is not None and hasattr(sys.stdout, 'reconfigure'):
        sys.stdout.reconfigure(encoding='utf-8', errors='replace', line_buffering=True)
        sys.stderr.reconfigure(encoding='utf-8', errors='replace', line_buffering=True)
    if sys.argv[1:2] == ['--helper']:
        helper, arguments = sys.argv[2], sys.argv[3:]
        if helper == 'materialize':
            from scripts import materialize_bloat
            def interrupted(signum, frame):
                raise InterruptedError('Bloat download cancelled')
            signal.signal(signal.SIGTERM, interrupted)
            sys.argv = ['materialize_bloat'] + arguments
            sys.exit(materialize_bloat.main())
        elif helper == 'avbtool':
            from build_tools_assets import avbtool
            avbtool.AvbTool().run(['avbtool'] + arguments)
        else:
            raise SystemExit('Unknown worker helper')
    else:
        sys.exit(main())
