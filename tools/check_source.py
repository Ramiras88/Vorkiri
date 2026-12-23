"""Local preflight. Inspect worktree, exact Git index or all reachable Git trees. No network."""
import argparse
import hashlib
from pathlib import Path
import re
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
MANIFEST = 'tools/source.list'
# Allow schemes used in the source tree. Require review for other literal URLs.
LINK = re.compile(
    rb"(?i)\b(?!(?:https?|wss?|unix|sivryn|(?:registry|git)\+https)://)"
    rb"[a-z][a-z0-9+.\-]*://[^\s\"']{6,}"
)
RULES = {
    'private material': rb'-----BEGIN (?:[A-Z0-9 ]+ )?(?:PRIVATE KEY|CERTIFICATE)-----',
    'access code': rb'VK[12]\.(?:[A-Za-z0-9_-]+\.)?[A-Za-z0-9_-]{44,}',
    'token': rb'(?:gh[pousr]_[A-Za-z0-9]{30,}|github_pat_\w{40,}|AKIA[A-Z0-9]{16}|eyJ[\w-]{15,}\.[\w-]{15,}\.[\w-]{15,})',
    'home path': rb'(?i)\b[a-z]:[\\/]+(?:AI|Users|Documents and Settings)[\\/]',
    'url credentials': rb'(?i)\b(?:postgres(?:ql)?|https?|ssh)://[^/\s"@]+:[^/\s"@]+@',
    'literal credential': rb'''(?i)\b(?:password|private_key|secret|access_token|api_key)\s*[:=]\s*["'][a-zA-Z0-9/+_=-]{24,}["']''',
}


def git(*args):
    return subprocess.check_output(['git', *args], cwd=ROOT)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def inspect(name, data, approved):
    if b'\0' in data:
        if approved != 'asset:' + digest(data):
            yield 'unapproved binary'
        return
    if approved.startswith('asset:'):
        yield 'asset mismatch'
    for category, pattern in RULES.items():
        for match in re.finditer(pattern, data):
            yield '%s line %d' % (category, data.count(b'\n', 0, match.start()) + 1)
    links = LINK.findall(data)
    if links and approved != 'fixture:' + digest(b'\0'.join(links)):
        yield 'unapproved profile literal'
    if not links and approved.startswith('fixture:'):
        yield 'stale fixture pin'


def check(files):
    entries = {}
    for line in files[MANIFEST].decode().splitlines():
        flag, name = line.split(' ', 1)
        if name in entries or not re.fullmatch(r'(?:source|(?:asset|fixture):[a-f0-9]{64})', flag):
            raise ValueError('invalid manifest')
        entries[name] = flag
    errors = 0
    for name in sorted(files.keys() ^ entries.keys()):
        print('Unexpected or missing:', name)
        errors += 1
    for name in sorted(files.keys() & entries.keys()):
        for issue in inspect(name, files[name], entries[name]):
            print(name, issue)
            errors += 1
    if errors:
        raise ValueError(f'{errors} findings; inspect locally')
    print('OK:', len(files), 'files')


def tree(rev):
    result = {}
    rows = git('ls-tree', '-rz', rev).split(b'\0')[:-1]
    proc = subprocess.Popen(['git', 'cat-file', '--batch'], cwd=ROOT, stdin=subprocess.PIPE, stdout=subprocess.PIPE)
    try:
        for row in rows:
            info, path = row.split(b'\t', 1)
            mode, kind, oid = info.split()
            if kind != b'blob' or mode not in (b'100644', b'100755'):
                raise ValueError('non-regular Git entry')
            proc.stdin.write(oid+b'\n')
            proc.stdin.flush()
            header = proc.stdout.readline().split()
            if header[:2] != [oid, b'blob'] or int(header[2]) > 8*1024*1024:
                raise ValueError('unexpected blob')
            result[path.decode()] = proc.stdout.read(int(header[2]))
            if proc.stdout.read(1) != b'\n':
                raise ValueError('incomplete blob')
    finally:
        proc.stdin.close()
        proc.wait(timeout=10)
    if proc.returncode:
        raise ValueError('cat-file failed')
    return result


def main():
    opts = argparse.ArgumentParser(description=__doc__)
    opts.add_argument('--index', action='store_true')
    opts.add_argument('--history', action='store_true')
    args = opts.parse_args()
    if args.index:
        check(tree(git('write-tree').decode().strip()))
    elif args.history:
        revisions = git('rev-list', '--all').decode().splitlines()
        if not revisions:
            raise ValueError('no commits')
        for rev in revisions:
            check(tree(rev))
        print('Checked commits:', len(revisions))
    else:
        paths = git('ls-files', '-z', '--cached', '--others', '--exclude-standard').decode().split('\0')[:-1]
        content = {}
        for name in paths:
            path = ROOT / name
            if path.is_symlink() or not path.resolve().is_relative_to(ROOT) or not path.is_file():
                raise ValueError('not a local regular file')
            content[name] = path.read_bytes()
        check(content)


if __name__ == '__main__':
    try:
        main()
    except (ValueError, KeyError) as error:
        sys.exit(f'Check failed: {error}')
