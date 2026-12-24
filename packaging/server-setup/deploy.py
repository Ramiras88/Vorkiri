"""One reviewed, digest-pinned Vorkiri installation. Executed by the pinned SSH child.
The VPS pulls fixed Docker Hub manifests after confirmation. Never print subprocess output.
"""
import hashlib
import ipaddress
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import signal
import subprocess as sp
import sys
import time

ROOT = Path('/opt/vorkiri')
LABEL = 'io.vorkiri.install'
PROJECT = 'vorkiri'
SIZE = 5510748
DIGEST = '266fc5f6f1fcc3ecceaceae8545f8ac4933e52c08dbe7c8572c8031f3f02e1b7'
# linux/amd64 manifests from the reviewed image indexes; Debian from API provenance.
SOURCES = {
    'pg': 'docker.io/library/postgres@sha256:e36f9d7e8a6e720033ec2c0e2592d0bcbdd805a9dc76f03345ff107388c4af79',
    'rtc': 'docker.io/livekit/livekit-server@sha256:04668840140552c7e5d7faf28959cbf2256fb04ea641c4fd23ea69cbf3d7d105',
    'edge': 'docker.io/library/nginx@sha256:62223d644fa234c3a1cc785ee14242ec47a77364226f1c811d2f669f96dc2ac8',
    'base': 'docker.io/library/debian@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0',
}
# Classic Docker reports the config ID; the containerd store may report the manifest ID.
CONFIGS = {
    'pg': 'sha256:3489980cd9c3fb65e251bedfaf4d04da2c088b63580c2c161c03bca50c589938',
    'rtc': 'sha256:0e20c255a2c17000c52d0631b79737a4216c06bc51df13878768df01261c8dfd',
    'edge': 'sha256:6769dc3a703c719c1d2756bda113659be28ae16cf0da58dd5fd823d6b9a050ea',
}
BASE_DIFF = 'sha256:54ae9782e24f4abba5eebc5cc388f983b590abb011b69f20e0e592240bb7a698'
DOCKER = ['docker', '-H', 'unix:///var/run/docker.sock']
COMPOSE = DOCKER + ['compose', '-p', PROJECT, '-f', 'compose.yaml']
UNIT = 'vorkiri-backup'
STAGE = 'precheck'

def require(ok):
    if not ok:
        raise ValueError('installation precondition failed')


def validate(ip, name, profile, docker, trial):
    address = ipaddress.IPv4Address(ip)
    require(str(address) == ip and not (address.is_loopback or address.is_multicast or address.is_link_local or address.is_unspecified or address.is_reserved))
    require(isinstance(name, str) and 1 <= len(name.strip()) <= 48 and name == name.strip()
            and name.isprintable() and not any(ch in name for ch in '$\\"\'`#'))
    require(profile in ('lite', 'standard') and type(docker) is bool and type(trial) is bool)


def precheck(line, profile, docker, port):
    words = line.split()
    require(len(words) == 14 and words[:6] == ['VK1','ubuntu','24.04','x86_64','0','root'])
    require(words[11:] == ['0','0', 'absent' if docker else 'ready'])
    actual,cpu,ram,available,disk = map(int,words[6:11])
    require(actual == port and 1 <= actual <= 65535 and actual not in (18443,7881))
    require(cpu > 0 and ram >= 896 and 544 <= available <= ram and disk >= 4096)
    require(profile == ('standard' if ram >= 1408 and available >= 1216 else 'lite'))


def allowed_apt(plan):
    # apt can configure unrelated half-installed packages without an Inst line.
    allowed = {'runc', 'containerd', 'docker.io', 'docker-compose-v2', 'docker-cli'}
    installed = {}
    configured = set()
    for line in plan.splitlines():
        action = line.split(maxsplit=1)[:1]
        if not action or action[0] not in {'Inst', 'Conf', 'Remv', 'Purg'}:
            continue
        match = re.fullmatch(r'(Inst|Conf) ([^ ]+) \(([^\s()]+)(?: [^()]*)?\)', line)
        if not match:
            return False
        kind, name, version = match.groups()
        if kind == 'Inst':
            if name not in allowed or name in installed:
                return False
            installed[name] = version
        else:
            if installed.get(name) != version or name in configured:
                return False
            configured.add(name)
    return {'docker.io', 'docker-compose-v2'} <= installed.keys()


def owned(labels, key):
    return isinstance(labels,dict) and bool(re.fullmatch('[a-f0-9]{32}',key)) and labels.get(LABEL)==key


def receive(stream, path, size, digest):
    sha = hashlib.sha256()
    with path.open('xb') as f:
        try:
            while size:
                chunk=stream.read(min(1024*1024,size))
                require(chunk)
                sha.update(chunk)
                f.write(chunk)
                size-=len(chunk)
            require(sha.hexdigest()==digest)
        except BaseException:
            f.close()
            path.unlink()
            raise


def run(*args, data=b'', timeout=75):
    proc=sp.run(args,input=data,stdout=sp.PIPE,stderr=sp.DEVNULL,timeout=timeout,check=True)
    return proc.stdout.decode().strip()


def check_empty():
    # Initial installation and its rollback require a dedicated empty engine.
    for action in (['ps','-aq'],['volume','ls','-q'],['image','ls','-aq']):
        require(not run(*DOCKER,*action))
    require(set(run(*DOCKER,'network','ls','--format','{{.Name}}').split())=={'bridge','host','none'})
    require(shutil.disk_usage('/var/lib/docker').free >= 4096*1024**2)


def record(marker):
    global STAGE
    STAGE=marker
    with (ROOT/'stages.log').open('a') as f:
        f.write(marker+'\n')
        f.flush()
        os.fsync(f.fileno())


def create(name, content):
    with Path(name).open('x',encoding='utf8') as f:
        f.write(content)


def sql(db, text):
    return run(*COMPOSE,'exec','-T','pg','psql','-XAtq','-v','ON_ERROR_STOP=1','-U','vkowner','-d',db,data=text.encode())


def descriptor(kind,name):
    return json.loads(run(*DOCKER,kind,'inspect',name))[0]


def reference(role, doc):
    # Docker also prints familiar names (postgres@..., livekit/livekit-server@...).
    full = SOURCES[role]
    local = full.removeprefix('docker.io/')
    for ref in doc.get('RepoDigests') or []:
        if ref in (full, local, local.removeprefix('library/')):
            return ref
    return None


def tag(role, key):
    return 'vorkiri-' + role + ':' + key


def checked_image(name):
    doc = descriptor('image', name)
    require(doc['Os'] == 'linux' and doc['Architecture'] == 'amd64'
            and re.fullmatch('sha256:[0-9a-f]{64}', doc['Id']))
    return doc


def prepare_images(key, archive):
    # Bound the entire fetch/build phase. No retry by tag or with a different registry.
    deadline = time.monotonic() + 300
    def remaining():
        seconds = deadline - time.monotonic()
        require(seconds > 0)
        return seconds

    images = {}
    for role, ref in SOURCES.items():
        run(*DOCKER, 'pull', '--quiet', '--platform=linux/amd64', ref, timeout=remaining())
        doc = checked_image(ref)
        require(reference(role, doc))
        if role == 'base':
            require(doc['RootFS']['Layers'] == [BASE_DIFF])
            continue
        ident = doc['Id']
        require(ident in (CONFIGS[role], ref.split('@')[1]))
        local = tag(role, key)
        run(*DOCKER, 'tag', ident, local)
        require(checked_image(local)['Id'] == ident)
        images[role] = ident

    # The pinned two-file tarball is the entire build context; never send /opt/vorkiri.
    context = archive.read_bytes()
    require(len(context) == SIZE and hashlib.sha256(context).hexdigest() == DIGEST)
    local = tag('api', key)
    run(*DOCKER, 'build', '--platform=linux/amd64', '--pull=false', '--network=none', '--no-cache',
        '--force-rm', '--label', LABEL + '=' + key, '--tag', local, '-',
        data=context, timeout=remaining())
    api = checked_image(local)
    cfg = api['Config']
    require(owned(cfg.get('Labels'), key) and api['RootFS']['Layers'][:1] == [BASE_DIFF]
            and cfg['User'] == 'sivryn' and cfg['Entrypoint'] == ['/usr/local/bin/sivryn-server']
            and not any(cfg.get(k) for k in ('Cmd', 'Volumes', 'Healthcheck')))
    images['api'] = api['Id']
    require(len(set(images.values())) == 4)
    for role, ident in images.items():
        local = tag(role, key)
        require(checked_image(local)['Id'] == ident)
        os.environ['VK_' + role.upper() + '_IMAGE'] = local
    return images


def remove_images(key):
    # Started with an empty engine. Never delete by ID, force removal or prune caches.
    # Removing a tag can also drop refs/intermediate layers: enumerate again afterwards.
    def inventory():
        ids = set(run(*DOCKER, 'image', 'ls', '--no-trunc', '-aq').split())
        return [(ident, descriptor('image', ident)) for ident in ids]

    for ident, doc in inventory():
        tags = doc.get('RepoTags') or []
        if tag('api', key) in tags and owned((doc.get('Config') or {}).get('Labels'), key):
            run(*DOCKER, 'image', 'rm', tag('api', key))
        for role, config in CONFIGS.items():
            ref = reference(role, doc)
            if ref and tag(role, key) in tags and ident in (config, ref.split('@')[1]):
                run(*DOCKER, 'image', 'rm', tag(role, key))
    for ident, doc in inventory():
        # Docker 29 can expose a digest in both lists even after our tag is gone.
        # Never remove an image shared with another tag or repository.
        refs = set(doc.get('RepoTags') or []) | set(doc.get('RepoDigests') or [])
        for role in SOURCES:
            ref = reference(role, doc)
            if not ref or refs != {ref}:
                continue
            if role == 'base':
                if (doc.get('RootFS') or {}).get('Layers') != [BASE_DIFF]:
                    continue
            elif ident not in (CONFIGS[role], ref.split('@')[1]):
                continue
            run(*DOCKER, 'image', 'rm', ref)


def verify_project(key,profile,open_ports,images):
    caps={'lite':[160,120,168,32],'standard':[384,320,320,128]}[profile]
    for svc,cap in zip(('pg','api','rtc','edge'),caps):
        doc=descriptor('container',f'vorkiri-{svc}-1')
        require(doc['State']['Running'] and owned(doc['Config']['Labels'],key))
        require(doc['Image'] == images[svc])
        cfg=doc['HostConfig']
        require(cfg['Memory']==cfg['MemorySwap']==cap*1024**2 and not cfg['Privileged'])
        expected={'edge':{'18443/tcp'},'rtc':{'7881/tcp','7882/udp'}}.get(svc,set()) if open_ports else set()
        ports=cfg.get('PortBindings') or {}
        require(set(ports)==expected)
        for p,v in ports.items():
            require(len(v)==1 and v[0]['HostIp']=='0.0.0.0' and v[0]['HostPort']==p.split('/')[0])
    for volume in ('vorkiri_db','vorkiri_files'):
        require(owned(descriptor('volume',volume)['Labels'],key))


def layout(base, key, public):
    label='    labels: {io.vorkiri.install: '+json.dumps(key)+'}\n'
    base=base.replace('    <<: *base\n','    <<: *base\n'+label)
    if public:
        base=base.replace('  rtc:\n','  rtc:\n    networks: [default, ingress]\n    ports: ["0.0.0.0:7881:7881/tcp", "0.0.0.0:7882:7882/udp"]\n')
        base=base.replace('  edge:\n','  edge:\n    networks: [default, ingress]\n    ports: ["0.0.0.0:18443:18443/tcp"]\n')
        base+='\n  ingress:\n'+label
    return base.replace('    internal: true','    internal: true\n'+label)


def units(key):
    marker='# Vorkiri '+key+'\n'
    service=marker+"""[Unit]
Description=Vorkiri local backup
After=docker.service
[Service]
Type=oneshot
WorkingDirectory=/opt/vorkiri
ExecStart=/usr/bin/python3 -IB /opt/vorkiri/backup.py
UMask=0077
Nice=10
TimeoutStartSec=30min
NoNewPrivileges=yes
PrivateTmp=true
"""
    timer=marker+"""[Unit]
Description=Daily local Vorkiri backup
[Timer]
OnCalendar=*-*-* 04:15:00
Persistent=true
RandomizedDelaySec=15min
[Install]
WantedBy=timers.target
"""
    return {Path('/etc/systemd/system/'+UNIT+'.'+ext):value for ext,value in [('service',service),('timer',timer)]}


def rollback(key):
    # Never act on a different deployment or a completed installation.
    require(ROOT.resolve()==ROOT and (ROOT/'install.id').read_text().strip()==key and re.fullmatch('[a-f0-9]{32}',key))
    os.chdir(ROOT)
    if Path('committed').exists():
        return
    record('rollback')
    ours=[p for p,body in units(key).items() if p.is_file() and not p.is_symlink() and p.read_text()==body]
    if any(p.suffix=='.timer' for p in ours):
        run('systemctl','disable','--now',UNIT+'.timer')
    for p in ours:
        p.unlink()
    if ours:
        run('systemctl','daemon-reload')
    if Path('loading').exists():
        for kind,names in [('container',['vorkiri-'+s+'-1' for s in ('edge','rtc','api','pg')]),
                           ('network',['vorkiri_ingress','vorkiri_default']),('volume',['vorkiri_files','vorkiri_db'])]:
            known=run(*DOCKER,kind,'ls',*(['-a'] if kind=='container' else []),'--filter','label='+LABEL+'='+key,'--format','{{.Names}}' if kind=='container' else '{{.Name}}').split()
            for name in names:
                if name not in known:
                    continue
                meta=descriptor(kind,name)
                require(owned((meta['Config'] if kind=='container' else meta)['Labels'],key))
                identifier=meta.get('Id') or meta.get('ID') or name
                run(*DOCKER,kind,'rm',*(['-f'] if kind=='container' else []),identifier)
        remove_images(key)
    os.chdir('/opt')
    require((ROOT/'install.id').read_text().strip()==key and not (ROOT/'committed').exists())
    shutil.rmtree(ROOT)


def provision(options,files,stream):
    import select
    ip,name,profile,docker,trial,port=options
    validate(ip,name,profile,docker,trial)
    require(os.getuid()==0 and Path('/opt').resolve()==Path('/opt') and not os.path.lexists(ROOT))
    require(sys.platform=='linux' and not any(os.path.lexists(p) for p in units('unused')))
    os.umask(0o077)
    conn=os.environ['SSH_CONNECTION']
    os.environ.clear()
    os.environ.update(PATH='/usr/sbin:/usr/bin:/sbin:/bin',HOME='/root',LC_ALL='C.UTF-8',SSH_CONNECTION=conn,DEBIAN_FRONTEND='noninteractive')
    precheck(run('sh','-se',data=files['inspect.sh'].encode()),profile,docker,port)
    from cryptography import x509
    if not docker:
        check_empty()
    key=secrets.token_hex(16)
    ROOT.mkdir(mode=0o700)
    os.chdir(ROOT)
    create('install.id',key)
    try:
        record('prepare')
        for path in ('deploy.py','bootstrap.py','backup.py','standard.yaml','edge.conf'):
            create(path,files[path])
        timer='vkguard-'+key
        run('systemd-run','--unit='+timer,'--on-active=15m','--timer-property=AccuracySec=1s','/usr/bin/python3','-IB',str(ROOT/'deploy.py'),'rollback',key)
        if docker:
            record('packages')
            require(not any(os.path.lexists(p) for p in ('/var/lib/docker','/etc/docker','/run/docker.sock','/var/lib/containerd','/etc/containerd')))
            packages=['apt-get','--no-install-recommends','--no-upgrade','--no-remove','install','docker.io','docker-compose-v2']
            run('apt-get','update',timeout=120)
            require(allowed_apt(run(*packages,'-s')))
            run(*packages,'-y',timeout=150)
            check_empty()
        require(run(*DOCKER,'compose','version','--short').lstrip('v').startswith(('2.','5.')))
        record('receiving')
        print('SEND',flush=True)
        archive=Path('vorkiri-server.tar.gz')
        receive(stream,archive,SIZE,DIGEST)
        check_empty()
        record('images')
        create('loading',key)
        images=prepare_images(key,archive)
        archive.unlink()
        for volume in ('db','files'):
            v='vorkiri_'+volume
            require(not run(*DOCKER,'volume','ls','-q','--filter','name='+v))
            run(*DOCKER,'volume','create','--label',LABEL+'='+key,v)
            require(owned(descriptor('volume',v)['Labels'],key))
            os.environ['VK_'+volume.upper()+'_VOLUME']=v
        os.environ.update(VK_NAME=name,VK_SIGNAL='wss://'+ip+':18443')
        create('.env',''.join(k+'="'+v+'"\n' for k,v in os.environ.items() if k.startswith('VK_')))
        sys.path.insert(0,str(ROOT))
        import bootstrap
        record('certificates')
        receipt=bootstrap.prepare(ip)
        create('rtc.yaml',files['rtc.yaml'].replace('172.29.231.4',ip))
        base=files['compose.yaml']
        require(base.count('<<: *base')==4)
        create('compose.yaml',layout(base,key,False))
        if profile=='standard':
            COMPOSE.extend(['-f','standard.yaml'])
        create('profile',profile)
        run(*COMPOSE,'config','-q')
        record('database')
        run(*DOCKER,'run','--rm','--pull','never','--network','none','--read-only','--cap-drop','ALL','--cap-add','CHOWN','--security-opt','no-new-privileges','-v','vorkiri_files:/files','--entrypoint','chown',os.environ['VK_PG_IMAGE'],'10001:10001','/files')
        run(*COMPOSE,'up','-d','--wait','--wait-timeout','55','pg')
        bootstrap.initdb(sql)
        record('closed')
        run(*COMPOSE,'up','-d','--wait','--wait-timeout','55')
        time.sleep(3)
        verify_project(key,profile,False,images)
        require(descriptor('network','vorkiri_default')['Internal'])
        addr=descriptor('container','vorkiri-api-1')['NetworkSettings']['Networks']['vorkiri_default']['IPAddress']
        record('accounts')
        bootstrap.accounts('http://'+str(ipaddress.IPv4Address(addr))+':8080/api/v1',receipt,name,sql)
        record('backup')
        for args in ([],['--verify-latest']):
            try:
                run('/usr/bin/env','VK_SETUP_TRACE=lines','/usr/bin/python3','-IB','backup.py',*args)
            except sp.CalledProcessError as err:
                check=re.match(rb'CHECK ([0-9.]{1,55})\n',err.stdout)
                if check:
                    record('backup.'+check[1].decode())
                raise
        record('opening')
        require(not run('ss','-H','-ltnu','( sport = :7881 or sport = :7882 or sport = :18443 )'))
        if not trial:
            base=base.replace("restart: 'no'",'restart: unless-stopped')
        create('next.yaml',layout(base,key,True))
        os.replace('next.yaml','compose.yaml')
        run(*COMPOSE,'config','-q')
        run(*COMPOSE,'up','-d','--wait','--wait-timeout','55')
        time.sleep(3)
        verify_project(key,profile,True,images)
        record('verification')
        print(json.dumps(receipt,separators=(',',':')),flush=True)
        require(select.select([stream],[],[],100)[0] and stream.readline(10)==b'COMMIT\n')
        if not trial:
            for path,body in units(key).items():
                create(path,body)
            run('systemctl','daemon-reload')
            run('systemctl','enable','--now',UNIT+'.timer')
            run('systemctl','is-active',UNIT+'.timer')
            record('complete')
            create('committed',key)
            run('systemctl','stop',timer+'.timer')
        else:
            record('trial')
        print('DONE',flush=True)
    except BaseException as exc:
        step=STAGE
        trace=exc.__traceback__
        while trace:
            if Path(trace.tb_frame.f_code.co_filename).name in ('deploy.py','bootstrap.py'):
                step+='.'+str(trace.tb_lineno)
            trace=trace.tb_next
        try:
            rollback(key)
            run('systemctl','stop','vkguard-'+key+'.timer')
        finally:
            print('ERROR '+step,flush=True)
        raise


if __name__=='__main__':
    if len(sys.argv)==3 and sys.argv[1]=='rollback':
        rollback(sys.argv[2])
    else:
        raise SystemExit(2)
