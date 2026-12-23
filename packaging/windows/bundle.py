"""Package a reviewed Git tree and its pinned Windows client. Never runs Setup."""
import argparse
import hashlib
import io
import os
from pathlib import Path
import re
import subprocess
import sys
import zipfile

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parents[1] / 'tools'))
import check_source

ASSETS = {
    'Vorkiri.ico': 'docs/brand/Vorkiri.ico',
    'NOTICE.txt': 'NOTICE.md',
    'LICENSE': 'LICENSE',
    'legal23/AGPL-3.0.txt': 'LICENSE',
    'legal23/Fonts/OFL.txt': 'apps/desktop/assets/fonts/OFL.txt',
    'legal23/Fonts/TWEMOJI-LICENSE.txt': 'apps/desktop/assets/fonts/TWEMOJI-LICENSE.txt',
}
FILES = ('Vorkiri.exe', 'Source.zip', 'legal23/DEPENDENCIES.txt', *ASSETS)


def require(ok, message):
    if not ok:
        raise ValueError(message)


def sha(data):
    return hashlib.sha256(data).hexdigest()


def manifest(pins):
    return ''.join(f'{pins[k]}  {k}\n' for k in sorted(pins)).encode('ascii')


def parse(data):
    pins = {}
    for row in data.decode('ascii').splitlines():
        digest, _, name = row.partition('  ')
        require(re.fullmatch('[a-f0-9]{64}', digest) and name in FILES, 'invalid release entry')
        require(name not in pins, 'duplicate release entry')
        pins[name] = digest
    require(set(pins) == set(FILES), 'incomplete release')
    return pins


def previous(data, expected):
    require(sha(data) == expected, 'previous release manifest changed')
    return parse(data)


def rule(releases):
    groups = []
    for pins in releases:
        checked = parse(manifest(pins))
        checks = [f"Matches(Base, '{name}', '{digest}')" for name, digest in checked.items()]
        groups.append('(' + ' and\n    '.join(checks).replace('/', '\\') + ')')
    return ' or '.join(groups)


def dependencies(text):
    rows = set()
    for row in text.splitlines():
        match = re.fullmatch(r'([\w.-]+ v[\w+.-]+) (?:\(.*\) )?\| ([A-Za-z0-9 .+/()_-]*)',
                             row.removesuffix(' (*)'))
        require(match, 'unexpected cargo tree record')
        rows.add(match[1] + ' | ' + (match[2].strip() or 'see source'))
    require(rows, 'empty dependency inventory')
    return sorted(rows)


def archive(files):
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, 'w') as z:
        for name, data in sorted(files.items()):
            require(not any(p in ('', '.', '..') for p in name.split('/')) and not re.search(r'[:\\]', name),
                    'unsafe source path')
            z.writestr(zipfile.ZipInfo(name), data, compress_type=zipfile.ZIP_DEFLATED)
    with zipfile.ZipFile(buf) as z:
        require(len(files) == len(z.namelist()) and all(z.read(k) == v for k, v in files.items()), 'source mismatch')
    return buf.getvalue()


def client(path, expected, version):
    import win32api
    data = path.read_bytes()
    require(sha(data) == expected and data[:2] == b'MZ', 'client digest or format')
    offset = int.from_bytes(data[60:64], 'little')
    require(data[offset:offset+6] == b'PE\x00\x00\x64\x86', 'expected AMD64 PE')
    info = win32api.GetFileVersionInfo(str(path), '\\')
    for field in ('FileVersion', 'ProductVersion'):
        ms, ls = info[field + 'MS'], info[field + 'LS']
        require(f'{ms >> 16}.{ms & 65535}.{ls >> 16}.{ls & 65535}' == version, field)
    lang, code = win32api.GetFileVersionInfo(str(path), r'\VarFileInfo\Translation')[0]
    for name, value in [('ProductName', 'Vorkiri'), ('OriginalFilename', 'Vorkiri.exe'), ('FileVersion', version)]:
        key = f'\\StringFileInfo\\{lang:04x}{code:04x}\\{name}'
        require(win32api.GetFileVersionInfo(str(path), key) == value, name)
    return data


def render(files, version, lines, releases):
    script = files.get('packaging/windows/Vorkiri.iss')
    require(script, 'missing frozen installer script')
    template = script.decode('utf-8-sig')
    for key, value in [('@VERSION@', version), ('@FILES@', '\n'.join(lines)), ('@ACCEPT@', rule(releases))]:
        require(key in template, 'installer template mismatch')
        template = template.replace(key, value)
    return template


def package(a):
    require(re.fullmatch('[a-f0-9]{40}', a.tree), 'expected a frozen Git object ID')
    files = check_source.tree(a.tree)
    check_source.check(files)
    build = re.search(rb'let build = (\d+)u16;', files['apps/desktop/build.rs'])[1].decode()
    version = '0.1.0.' + build
    rows = dependencies(a.deps.read_text(encoding='utf-8'))
    for component in ('sivryn-desktop', 'sivryn-media', 'webrtc-sys'):
        require(any(row.startswith(component + ' v') for row in rows), 'incomplete cargo tree')
    payload = {name: files[src] for name, src in ASSETS.items()}
    payload['Vorkiri.exe'] = client(a.exe, a.sha256, version)
    payload['Source.zip'] = archive(files)
    header = 'Rust dependencies (normal edges only). See NOTICE.txt and Source.zip for native components.\n'
    payload['legal23/DEPENDENCIES.txt'] = (header + '\n'.join(rows) + '\n').encode()
    pins = {k: sha(v) for k, v in payload.items()}
    releases = [pins]
    if a.previous:
        path, digest = a.previous
        releases.append(previous(Path(path).read_bytes(), digest))
    require(files.get('packaging/windows/bundle.py') == Path(__file__).read_bytes(), 'wrong packaging revision')
    lines = []
    a.work.mkdir(parents=True, exist_ok=False)
    stage = a.work.resolve()
    for i, name in enumerate(FILES):
        src = f'item{i}.bin'
        (stage / src).write_bytes(payload[name])
        dest = '{app}' + (('\\' + str(Path(name).parent)) if '/' in name else '')
        lines.append(f'Source: "{src}"; DestDir: "{dest}"; DestName: "{Path(name).name}"; Flags: ignoreversion')
    text = render(files, version, lines, releases)
    (stage / 'Vorkiri.iss').write_text(text, encoding='utf-8-sig')
    (stage / 'Vorkiri.ico').write_bytes(payload['Vorkiri.ico'])
    (stage / 'payload.sha256').write_bytes(manifest(pins))
    env = dict.fromkeys(('TEMP', 'TMP', 'TMPDIR', 'APPDATA', 'LOCALAPPDATA', 'HOME', 'USERPROFILE'), str(stage))
    env.update(SystemRoot=os.environ['SystemRoot'], WINDIR=os.environ['SystemRoot'],
               PATH=str(Path(os.environ['SystemRoot']) / 'System32'))
    require(a.iscc.name.lower() == 'iscc.exe' and sha(a.iscc.read_bytes()) == a.compiler_sha256, 'compiler digest')
    for smoke in (False, True):
        for i, name in enumerate(FILES):
            require(sha((stage / f'item{i}.bin').read_bytes()) == pins[name], name)
        args = [a.iscc.resolve(), '/Q', *(['/DIsolatedSmoke'] if smoke else []), 'Vorkiri.iss']
        result = subprocess.run(args, cwd=stage, env=env, capture_output=True, timeout=360,
                                stdin=subprocess.DEVNULL, creationflags=subprocess.CREATE_NO_WINDOW)
        if result.returncode:
            print((result.stdout + result.stderr).decode('utf-8', 'replace')[-1600:], file=sys.stderr)
            result.check_returncode()
    out = stage / 'output'
    setup = f'Vorkiri-{version}-x64-Setup.exe'
    smoke = f'Smoke-{version}.exe'
    require({p.name for p in out.iterdir()} == {setup, smoke}, 'unexpected compiler output')
    (stage / smoke).write_bytes((out / smoke).read_bytes())
    (out / smoke).unlink()
    (out / 'SHA256SUMS').write_bytes(manifest({setup: sha((out / setup).read_bytes())}))
    print('PACKAGED', version, len(rows), 'dependencies; manifest', sha(manifest(pins)))


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--tree', required=True)
    p.add_argument('--exe', type=Path, required=True)
    p.add_argument('--sha256', required=True)
    p.add_argument('--deps', type=Path, required=True)
    p.add_argument('--work', type=Path, required=True)
    p.add_argument('--iscc', type=Path, required=True)
    p.add_argument('--compiler-sha256', required=True)
    mode = p.add_mutually_exclusive_group(required=True)
    mode.add_argument('--previous', nargs=2, metavar=('MANIFEST', 'SHA256'))
    mode.add_argument('--fresh-only', action='store_true')
    package(p.parse_args())
