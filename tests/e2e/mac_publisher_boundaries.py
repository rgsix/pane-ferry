#!/usr/bin/env python3
"""Compile the production publisher with a probe, using the macOS Command Line Tools."""
from pathlib import Path
import subprocess
import tempfile

root = Path(__file__).resolve().parents[2]
sources = root / 'apps/mac-node/Sources'
hardware = sources / 'DisplayHardware'


def run_publisher_probe(*names):
    with tempfile.TemporaryDirectory(prefix='paneferry-publisher-') as directory:
        tmp = Path(directory)
        (tmp / 'module.modulemap').write_text(
            f'module DisplayHardware {{ header "{hardware}/include/DisplayHardware.h" export * }}\n')
        obj = tmp / 'display.o'
        subprocess.run(['xcrun', 'clang', '-fobjc-arc', '-I', hardware / 'include', '-c',
                        hardware / 'DisplayHardware.m', '-o', obj], check=True, timeout=60)
        files = sorted(p for p in (sources / 'PaneFerryNode').glob('*.swift') if p.name != 'main.swift')
        probe = tmp / 'probe'
        subprocess.run(['xcrun', 'swiftc', '-module-cache-path', tmp / 'modules', '-I', tmp, *files,
                        *(root / 'tests/swift' / name for name in names), obj, '-o', probe],
                       check=True, timeout=180)
        subprocess.run([probe], check=True, timeout=40)


if __name__ == '__main__':
    run_publisher_probe('MacPublisherBoundarySmoke.swift', 'MacSystemAudioSmoke.swift')
