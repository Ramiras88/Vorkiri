"""Package a reviewed Git tree and its pinned Windows client. Never runs Setup."""
import argparse
import hashlib
import io
import os
from pathlib import Path, PureWindowsPath
import re
import stat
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
BASE_FILES = ('Vorkiri.exe', 'Source.zip', 'legal23/DEPENDENCIES.txt', *ASSETS)
SERVER = 'vorkiri-server.tar.gz'
NOTICES = 'Third-Party-Licenses.zip'
FILES = BASE_FILES + (NOTICES,)
OWNER_FILES = BASE_FILES + (SERVER, NOTICES)
NOTICE_DOCUMENTS = {'Packages.tsv', 'LICENSE', 'rtc/ffmpeg/COPYING.LGPLv2.1',
                    'rtc/openh264/LICENSE', 'rtc/webrtc/LICENSE', 'rtc/LiveKit/LICENSE.md'}


def require(ok, message):
    if not ok:
        raise ValueError(message)


def sha(data):
    return hashlib.sha256(data).hexdigest()


def server_archive(files, path):
    source = files.get('apps/desktop/src/provision.rs', b'')
    lengths = re.findall(rb'^const ARCHIVE_LEN: u64 = ([1-9][0-9]*);\r?$', source, re.M)
    digests = re.findall(rb'^const ARCHIVE_SHA: &str = "([a-f0-9]{64})";\r?$', source, re.M)
    require(len(lengths) == len(digests) == 1, 'invalid frozen server archive pins')
    size = int(lengths[0])
    require(path.is_file() and path.stat().st_size == size, 'server archive length')
    data = path.read_bytes()
    require(len(data) == size and sha(data) == digests[0].decode('ascii'), 'server archive digest')
    return data


def notices_archive(path, expected):
    require(path.is_file() and not path.is_symlink(), 'missing notices archive')
    data = path.read_bytes()
    require(sha(data) == expected, 'notices digest')
    # Check the same bytes we stage. Even a correctly pinned Source.zip is not a notices bundle.
    try:
        with zipfile.ZipFile(io.BytesIO(data)) as z:
            seen = set()
            for entry in z.infolist():
                name = entry.filename.removesuffix('/')
                require(name.casefold() not in seen and entry.filename == entry.orig_filename
                        and not re.search(r'[:\\]', name)
                        and all(p and not p.endswith(('.', ' ')) for p in name.split('/'))
                        and not stat.S_ISLNK(entry.external_attr >> 16), 'unsafe notices entry')
                seen.add(name.casefold())
            require(NOTICE_DOCUMENTS <= {i.filename for i in z.infolist() if i.file_size},
                    'incomplete notices archive')
            require(z.testzip() is None, 'damaged notices archive')
    except zipfile.BadZipFile as exc:
        raise ValueError('invalid notices archive') from exc
    return data


def manifest(pins):
    return ''.join(f'{pins[k]}  {k}\n' for k in sorted(pins)).encode('ascii')


def parse(data, *, owner=False, allow_legacy=False):
    expected = OWNER_FILES if owner else FILES
    pins = {}
    for row in data.decode('ascii').splitlines():
        digest, _, name = row.partition('  ')
        require(re.fullmatch('[a-f0-9]{64}', digest) and name in expected, 'invalid release entry')
        require(name not in pins, 'duplicate release entry')
        pins[name] = digest
    if allow_legacy and NOTICES not in pins:
        expected = BASE_FILES + ((SERVER,) if owner else ())
    require(set(pins) == set(expected), 'incomplete release')
    return pins


def previous(data, expected, *, owner=False):
    require(sha(data) == expected, 'previous release manifest changed')
    return parse(data, owner=owner, allow_legacy=True)


def rule(releases):
    groups = []
    # Current Owner (if present) and Client always precede the pinned previous releases.
    current_count = 2 if SERVER in releases[0] else 1
    for index, pins in enumerate(releases):
        checked = parse(manifest(pins), owner=SERVER in pins, allow_legacy=index >= current_count)
        checks = [f"Matches(Base, '{name}', '{digest}')" for name, digest in checked.items()]
        if SERVER not in checked:
            checks.insert(0, f"Absent(Base + '{SERVER}')")
        if NOTICES not in checked:
            checks.insert(0, f"Absent(Base + '{NOTICES}')")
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


def build_payload(files, exe, rows, edition, server_path, old, notices_path, notices_sha256):
    require(edition in ('client', 'owner') and (edition == 'owner') == (server_path is not None),
            'wrong server archive option for edition')
    notices = notices_archive(notices_path, notices_sha256)
    header = f'Rust dependencies (normal edges only). See NOTICE.txt, {NOTICES} and Source.zip.\n'
    payload = {
        'Vorkiri.exe': exe,
        'Source.zip': archive(files),
        'legal23/DEPENDENCIES.txt': (header + '\n'.join(rows) + '\n').encode(),
        **{name: files[src] for name, src in ASSETS.items()},
    }
    # Keep the edition identifiable even if an Owner installation loses its archive.
    notice = payload['NOTICE.txt']
    owner_notice = notice + '\nКомплект для Windows: Vorkiri Owner.\n'.encode()
    payload['NOTICE.txt'] = notice + '\nКомплект для Windows: Vorkiri Client.\n'.encode()
    client_pins = {k: sha(v) for k, v in payload.items()}
    client_pins[NOTICES] = notices_sha256
    releases = [client_pins]
    if edition == 'owner':
        payload['NOTICE.txt'] = owner_notice
        payload[SERVER] = server_archive(files, server_path)
        owner_pins = {**client_pins, 'NOTICE.txt': sha(owner_notice), SERVER: sha(payload[SERVER])}
        releases.insert(0, {k: owner_pins[k] for k in OWNER_FILES})
    payload[NOTICES] = notices
    if old is not None:
        require(SERVER not in old and old['NOTICE.txt'] != sha(owner_notice), 'expected a plain previous release')
        releases.append(old)
    return payload, releases


def render(files, version, edition, releases, old_owner=None):
    names = OWNER_FILES if edition == 'owner' else FILES
    require(edition in ('client', 'owner') and releases and tuple(releases[0]) == names
            and all(SERVER not in pins for pins in releases[1:]), 'wrong payload for edition')
    if old_owner is not None:
        require(edition == 'owner' and len(releases) == 3, 'previous Owner requires previous Client')
        old_client = releases[-1]
        require(set(old_owner) == set(old_client) | {SERVER}
                and old_owner['NOTICE.txt'] != old_client['NOTICE.txt']
                and all(old_owner[k] == old_client[k] for k in old_client if k != 'NOTICE.txt'),
                'previous Owner does not match previous Client')
        releases = [*releases, old_owner]
    lines = []
    for i, name in enumerate(names):
        dest = PureWindowsPath('{app}', name)
        lines.append(f'Source: "item{i}.bin"; DestDir: "{dest.parent}"; DestName: "{dest.name}"; Flags: ignoreversion')
    script = files.get('packaging/windows/Vorkiri.iss')
    require(script, 'missing frozen installer script')
    template = script.decode('utf-8-sig')
    for key, value in [('@VERSION@', version), ('@EDITION@', edition.capitalize()),
                       ('@FILES@', '\n'.join(lines)), ('@ACCEPT@', rule(releases))]:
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
    require(files.get('packaging/windows/bundle.py') == Path(__file__).read_bytes(), 'wrong packaging revision')
    old = None
    if a.previous:
        path, digest = a.previous
        old = previous(Path(path).read_bytes(), digest)
    old_owner = None
    if a.previous_owner:
        path, digest = a.previous_owner
        old_owner = previous(Path(path).read_bytes(), digest, owner=True)
    payload, releases = build_payload(files, client(a.exe, a.sha256, version), rows, a.edition,
                                      a.server_archive, old, a.notices, a.notices_sha256)
    pins = releases[0]
    text = render(files, version, a.edition, releases, old_owner)
    require(a.iscc.name.lower() == 'iscc.exe' and sha(a.iscc.read_bytes()) == a.compiler_sha256, 'compiler digest')
    a.work.mkdir(parents=True, exist_ok=False)
    stage = a.work.resolve()
    for i, name in enumerate(pins):
        (stage / f'item{i}.bin').write_bytes(payload[name])
    del payload
    (stage / 'Vorkiri.iss').write_text(text, encoding='utf-8-sig')
    (stage / 'Vorkiri.ico').write_bytes(files[ASSETS['Vorkiri.ico']])
    (stage / 'payload.sha256').write_bytes(manifest(pins))
    env = dict.fromkeys(('TEMP', 'TMP', 'TMPDIR', 'APPDATA', 'LOCALAPPDATA', 'HOME', 'USERPROFILE'), str(stage))
    env.update(SystemRoot=os.environ['SystemRoot'], WINDIR=os.environ['SystemRoot'],
               PATH=str(Path(os.environ['SystemRoot']) / 'System32'))
    for smoke in (False, True):
        for i, name in enumerate(pins):
            with (stage / f'item{i}.bin').open('rb') as staged:
                require(hashlib.file_digest(staged, 'sha256').hexdigest() == pins[name], name)
        args = [a.iscc.resolve(), '/Q', *(['/DIsolatedSmoke'] if smoke else []), 'Vorkiri.iss']
        result = subprocess.run(args, cwd=stage, env=env, capture_output=True, timeout=360,
                                stdin=subprocess.DEVNULL, creationflags=subprocess.CREATE_NO_WINDOW)
        if result.returncode:
            print((result.stdout + result.stderr).decode('utf-8', 'replace')[-1600:], file=sys.stderr)
            result.check_returncode()
    out = stage / 'output'
    label = a.edition.capitalize()
    setup = f'Vorkiri-{label}-{version}-x64-Setup.exe'
    smoke = f'Smoke-{label}-{version}.exe'
    require({p.name for p in out.iterdir()} == {setup, smoke}, 'unexpected compiler output')
    (out / smoke).rename(stage / smoke)
    with (out / setup).open('rb') as binary:
        (out / 'SHA256SUMS').write_bytes(manifest({setup: hashlib.file_digest(binary, 'sha256').hexdigest()}))
    print('PACKAGED', label, version, len(rows), 'dependencies; manifest', sha(manifest(pins)))


def arguments(argv=None):
    p = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    p.add_argument('--edition', choices=('client', 'owner'), required=True)
    p.add_argument('--server-archive', type=Path, help='required for owner only')
    p.add_argument('--tree', required=True)
    p.add_argument('--exe', type=Path, required=True)
    p.add_argument('--sha256', required=True)
    p.add_argument('--deps', type=Path, required=True)
    p.add_argument('--notices', type=Path, required=True, help='reviewed Third-Party-Licenses.zip')
    p.add_argument('--notices-sha256', required=True)
    p.add_argument('--work', type=Path, required=True)
    p.add_argument('--iscc', type=Path, required=True)
    p.add_argument('--compiler-sha256', required=True)
    mode = p.add_mutually_exclusive_group(required=True)
    mode.add_argument('--previous', nargs=2, metavar=('MANIFEST', 'SHA256'))
    mode.add_argument('--fresh-only', action='store_true')
    p.add_argument('--previous-owner', nargs=2, metavar=('MANIFEST', 'SHA256'),
                   help='also accept the matching previous Owner (requires --edition owner and --previous)')
    args = p.parse_args(argv)
    if args.previous_owner and (args.edition != 'owner' or not args.previous):
        p.error('--previous-owner requires --edition owner and --previous')
    if (args.edition == 'owner') != (args.server_archive is not None):
        p.error('--server-archive is required for owner and forbidden for client')
    return args


if __name__ == '__main__':
    package(arguments())
