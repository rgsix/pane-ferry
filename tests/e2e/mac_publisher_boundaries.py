#!/usr/bin/env python3
"""Compile the production publisher with a probe, using the macOS Command Line Tools."""
from pathlib import Path
import os
import subprocess
import tempfile

root = Path(__file__).resolve().parents[2]
sources = root / 'apps/mac-node/Sources'
hardware = sources / 'DisplayHardware'


def probe_opus():
    # Reuse the independent decoder built by the Rust audio tests. A standalone
    # probe can also use a local Homebrew installation. No publisher dependency.
    target = Path(os.environ.get('CARGO_TARGET_DIR', root / 'target')).resolve()
    # Cargo can put the build hash beside the package name or one level below it.
    build = target / 'debug/build'
    builds = sorted(
        [*build.glob('opusic-sys-*/out'), *build.glob('opusic-sys/*/out')],
        key=lambda path: path.stat().st_mtime, reverse=True,
    )
    for prefix in [*builds, Path('/opt/homebrew/opt/opus'), Path('/usr/local/opt/opus')]:
        header, library = prefix / 'include/opus/opus.h', prefix / 'lib/libopus.a'
        if header.is_file() and library.is_file():
            return header, library
    raise RuntimeError('libopus missing for cross-decoding. Run cargo test -p paneferry-audio first.')


def run_publisher_probe(*names):
    with tempfile.TemporaryDirectory(prefix='paneferry-publisher-') as directory:
        tmp = Path(directory)
        modules = f'module DisplayHardware {{ header "{hardware}/include/DisplayHardware.h" export * }}\n'
        libraries = []
        if 'MacSystemAudioSmoke.swift' in names:
            header, library = probe_opus()
            modules += f'module LibOpus {{ header "{header}" export * }}\n'
            libraries.append(library)
        (tmp / 'module.modulemap').write_text(modules)
        obj = tmp / 'display.o'
        subprocess.run(['xcrun', 'clang', '-fobjc-arc', '-I', hardware / 'include', '-c',
                        hardware / 'DisplayHardware.m', '-o', obj], check=True, timeout=60)
        files = sorted(p for p in (sources / 'PaneFerryNode').glob('*.swift') if p.name != 'main.swift')
        probe = tmp / 'probe'
        subprocess.run(['xcrun', 'swiftc', '-module-cache-path', tmp / 'modules', '-I', tmp, *files,
                        *(root / 'tests/swift' / name for name in names), obj, *libraries, '-o', probe],
                       check=True, timeout=180)
        subprocess.run([probe], check=True, timeout=40)


if __name__ == '__main__':
    run_publisher_probe('MacPublisherBoundarySmoke.swift', 'MacSystemAudioSmoke.swift')
