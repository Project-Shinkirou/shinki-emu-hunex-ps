"""Build the HuneX PS library. CoreKit owns closure resolution and staging."""
import argparse
import os
from pathlib import Path
import subprocess

ROOT = Path(__file__).resolve().parents[1]


def redist():
    if path := os.environ.get('VCToolsRedistDir'):
        return Path(path)
    finder = Path(os.environ['ProgramFiles(x86)']) / 'Microsoft Visual Studio/Installer/vswhere.exe'
    install = subprocess.check_output([
        finder, '-latest', '-products', '*', '-requires',
        'Microsoft.VisualStudio.Component.VC.Tools.x86.x64', '-property', 'installationPath',
    ], text=True).strip()
    versions = Path(install) / 'VC/Redist/MSVC'
    return max((p for p in versions.iterdir() if (p / 'x64').is_dir() and all(
        part.isdigit() for part in p.name.split('.'))), key=lambda p: tuple(map(int, p.name.split('.'))))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    targets = {
        'standalone': {'x86_64-pc-windows-msvc', 'x86_64-unknown-linux-gnu',
                       'aarch64-apple-darwin', 'x86_64-apple-darwin',
                       'aarch64-linux-android', 'x86_64-linux-android'},
        'signed-input': {'aarch64-apple-ios', 'aarch64-unknown-linux-ohos'},
    }
    parser.add_argument('--target', required=True)
    parser.add_argument('--mode', required=True, choices=targets)
    parser.add_argument('--out', required=True, type=Path)
    args = parser.parse_args()
    if args.target not in targets[args.mode]:
        parser.error(f'{args.target} is not a {args.mode} target')
    args.out.mkdir(parents=True, exist_ok=True)
    env = os.environ.copy()
    if args.target == 'x86_64-pc-windows-msvc':
        env['VCToolsRedistDir'] = str(redist())
        if path := env.get('GITHUB_ENV'):
            with open(path, 'a', encoding='utf-8') as output:
                print('VCToolsRedistDir=' + env['VCToolsRedistDir'], file=output)
    if args.target == 'aarch64-apple-ios':
        env['IPHONEOS_DEPLOYMENT_TARGET'] = '16.0'
    flags = ['--locked', '--target', args.target]
    if args.target == subprocess.check_output(['rustc', '--print', 'host-tuple'], text=True).strip():
        subprocess.run(['cargo', 'test', *flags, '--workspace', '--lib', '--tests'], cwd=ROOT, env=env, check=True)
    with (args.out / 'cargo.jsonl').open('wb') as log:
        subprocess.run(['cargo', 'build', *flags, '--release', '--lib', '-p', 'hunex-ps', '--features', 'dynamic-plugin-export',
                        '--message-format=json'], cwd=ROOT, env=env, stdout=log, check=True)


if __name__ == '__main__':
    main()
