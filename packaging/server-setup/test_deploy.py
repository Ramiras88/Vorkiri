import io, unittest, tempfile
from pathlib import Path
from deploy import validate, precheck, receive, allowed_apt, owned

class Finalization(unittest.TestCase):
    """Exercise the normal provision() path with no host services or real accounts."""

    def scenario(self, *, trial=False, ack=b'COMMIT\n', timer_error=False, failure=None):
        import contextlib, deploy, os, sys, yaml
        from unittest.mock import patch, Mock
        from types import SimpleNamespace
        from contextlib import ExitStack
        src = Path(__file__).resolve().parent
        files = {name: '' for name in ('deploy.py','bootstrap.py','backup.py','standard.yaml','edge.conf','inspect.sh')}
        files.update({'compose.yaml': (src/'compose.yaml').read_text(encoding='utf8'), 'rtc.yaml':'172.29.231.4'})
        events = []
        def command(*args, **kwargs):
            events.append(args)
            if args[0] == 'sh':
                return 'VK1 ubuntu 24.04 x86_64 0 root 2233 1 961 600 6500 0 0 ready'
            if 'version' in args: return '2.40.3'
            if 'pull' in args:
                self.assertIn('--platform=linux/amd64', args)
                self.assertRegex(args[-1], r'^docker\.io/(library/(postgres|nginx|debian)|livekit/livekit-server)@sha256:[0-9a-f]{64}$')
                if failure == 'tamper': (root/'vorkiri-server.tar.gz').write_bytes(b'x'*len(payload))
                if failure == 'pull' and 'nginx@' in args[-1]:
                    raise RuntimeError('pull failed')
            if 'build' in args:
                if failure == 'build': raise RuntimeError('build failed')
                self.assertEqual(kwargs['data'], payload)
            if args[:2] == ('systemctl','is-active') and timer_error:
                raise RuntimeError('timer failed')
            return ''
        def describe(kind, name):
            if kind == 'image':
                role = (name.split(':')[0][8:] if name.startswith('vorkiri-') else
                        next(r for r, ref in deploy.SOURCES.items() if ref == name))
                doc = dict(Os='linux', Architecture='amd64', RootFS={'Layers':[deploy.BASE_DIFF]},
                           Id=deploy.CONFIGS.get(role, 'sha256:'+'1'*64))
                if role == 'api':
                    doc['Config'] = dict(User='sivryn', Entrypoint=['/usr/local/bin/sivryn-server'],
                                         Labels={deploy.LABEL:'a'*32})
                    if failure == 'api': doc['Config']['User'] = 'root'
                else:
                    ref = deploy.SOURCES[role].removeprefix('docker.io/').removeprefix('library/')
                    doc['RepoDigests'] = [ref]
                    if role == 'pg' and failure == 'binding': doc['RepoDigests'] = ['other@'+ref.split('@')[1]]
                    if role == 'pg' and failure == 'id': doc['Id'] = 'sha256:'+'0'*64
                    if role == 'base' and failure == 'layer': doc['RootFS']['Layers'] = []
                    if role == 'edge' and failure == 'platform': doc['Architecture'] = 'arm64'
                    if name.startswith('vorkiri-') and failure == 'tag': doc['Id'] = 'sha256:'+'f'*64
                return doc
            if kind=='volume': return {'Labels':{deploy.LABEL:'a'*32}}
            if kind=='network': return {'Internal':True}
            return {'NetworkSettings':{'Networks':{'vorkiri_default':{'IPAddress':'172.18.0.4'}}}}
        fake = SimpleNamespace(prepare=Mock(return_value={}),initdb=Mock(),accounts=Mock())
        import hashlib
        payload = b'fixture context only'
        stream = io.BytesIO(payload + ack)
        output = io.StringIO()
        original_units=deploy.units
        with tempfile.TemporaryDirectory() as d, ExitStack() as stack:
            parent=Path(d).resolve()
            root=parent/'instance'
            def units(key):return {parent/p.name:s for p,s in original_units(key).items()}
            stack.enter_context(contextlib.chdir(parent))
            stack.enter_context(contextlib.redirect_stdout(output))
            stack.enter_context(patch.dict(os.environ, {'SSH_CONNECTION':'fixture'}, clear=False))
            stack.enter_context(patch.dict(sys.modules, {'bootstrap':fake}))
            stack.enter_context(patch.object(deploy.os,'getuid',return_value=0,create=True))
            stack.enter_context(patch.object(deploy.os,'umask'))
            stack.enter_context(patch.object(deploy.secrets,'token_hex',return_value='a'*32))
            stack.enter_context(patch.object(deploy.time,'sleep'))
            stack.enter_context(patch('select.select',return_value=([stream],[],[])))
            stack.enter_context(patch.object(sys,'platform','linux'))
            stack.enter_context(patch.object(sys,'path',list(sys.path)))
            # Use a real local absolute directory for the Linux /opt identity check.
            def local_path(name): return parent if name=='/opt' else Path(name)
            stack.enter_context(patch.multiple(deploy,Path=local_path,ROOT=root,STAGE='precheck',run=command,units=units,
                descriptor=describe,check_empty=Mock(),verify_project=Mock(),
                SIZE=len(payload), DIGEST=hashlib.sha256(payload).hexdigest(),
                rollback=lambda key:events.append(('rollback',key))))
            opts=('192.0.2.1','Комната','lite',False,trial,2233)
            if failure:
                with self.assertRaises((ValueError, RuntimeError)):
                    deploy.provision(opts,files,stream)
                self.assertFalse(any('create' in args or 'up' in args or 'run' in args for args in events))
                self.assertFalse(fake.prepare.called or fake.accounts.called or fake.initdb.called)
                self.assertFalse((root/'.env').exists() or (root/'committed').exists())
                self.assertEqual(events.count(('rollback','a'*32)), 1)
                self.assertIn('ERROR images.', output.getvalue())
                self.assertTrue(any('pull' in args for args in events))
                self.assertEqual(any('build' in args for args in events), failure in ('build','api'))
                return
            if ack!=b'COMMIT\n' or timer_error:
                with self.assertRaises(RuntimeError if timer_error else ValueError): deploy.provision(opts,files,stream)
            else:
                deploy.provision(opts,files,stream)
            self.assertTrue(fake.accounts.called)
            pulls = [args[-1] for args in events if 'pull' in args]
            self.assertEqual(len(pulls), 4)
            self.assertEqual(set(pulls), set(deploy.SOURCES.values()))
            self.assertFalse(any('load' in args for args in events))
            build, = [args for args in events if 'build' in args]
            self.assertEqual(build[-1], '-')
            self.assertIn('--network=none', build)
            volume = next(args for args in events if 'create' in args and 'volume' in args)
            for args in events:
                if 'pull' in args or 'build' in args:
                    self.assertLess(events.index(args), events.index(volume))
            import update
            env = update.settings((root/'.env').read_bytes(), 'a'*32)
            for role in ('pg', 'api', 'edge', 'rtc'):
                self.assertEqual(env[role.upper() + '_IMAGE'], 'vorkiri-' + role + ':' + 'a'*32)
            doc=yaml.safe_load((root/'compose.yaml').read_text(encoding='utf8'))
            self.assertEqual({s['pull_policy'] for s in doc['services'].values()}, {'never'})
            self.assertEqual({s['restart'] for s in doc['services'].values()}, {'no' if trial else 'unless-stopped'})
            success=ack==b'COMMIT\n' and not timer_error
            self.assertEqual(output.getvalue().endswith('DONE\n'),success)
            self.assertEqual(('rollback','a'*32) in events,not success)
            self.assertEqual((root/'committed').exists(),success and not trial)
            active=('systemctl','is-active','vorkiri-backup.timer')
            self.assertEqual(active in events,not trial and ack==b'COMMIT\n')
            if active in events:
                self.assertLess(events.index(('systemctl','enable','--now','vorkiri-backup.timer')),events.index(active))
                self.assertIn('Persistent=true',(parent/'vorkiri-backup.timer').read_text())
                self.assertIn('ExecStart=/usr/bin/python3 -IB /opt/vorkiri/backup.py',(parent/'vorkiri-backup.service').read_text())
            else:
                self.assertFalse(any(parent.glob('vorkiri-backup.*')))

    def test_fail_closed_before_data(self):
        for fault in ('pull', 'build', 'binding', 'id', 'layer', 'platform', 'tag', 'api', 'tamper'):
            with self.subTest(fault=fault):
                self.scenario(failure=fault)

    def test_normal_commit(self): self.scenario()
    def test_temporary_no_units(self): self.scenario(trial=True)
    def test_client_disconnect(self): self.scenario(ack=b'')
    def test_timer_refused(self): self.scenario(timer_error=True)


class Contract(unittest.TestCase):
    def test_exact_inputs(self):
        valid = ['192.0.2.1', 'Комната', 'lite', False, False]
        validate(*valid)
        for i,v in [(0,'127.0.0.1'),(0,'192.0.2.1;echo'),(1,'${bad}'),(1,'a\nb'),(2,'other'),(3,1),(4,'yes')]:
            args=valid.copy();args[i]=v
            with self.assertRaises(ValueError): validate(*args)
    def test_changed_facts(self):
        ok='VK1 ubuntu 24.04 x86_64 0 root 2233 1 961 600 6500 0 0 ready'
        precheck(ok,'lite',False,2233)
        for a,b in [('961','895'),('600','543'),('6500','4095'),('ready','absent'),('0 0 ready','0 1 ready'),('0 0 ready','1 0 ready'),('2233','22'),('root','other'),('24.04','22.04')]:
            with self.assertRaises(ValueError): precheck(ok.replace(a,b),'lite',False,2233)
        with self.assertRaises(ValueError):precheck(ok,'standard',False,2233)
        precheck(ok.replace('ready','absent'),'lite',True,2233)
        with self.assertRaises(ValueError):precheck(ok,'lite',True,2233)
    def test_apt(self):
        self.assertTrue(allowed_apt('Inst runc (a)\nInst docker.io (b)\nInst docker-compose-v2 (c)\nInst containerd (d)'))
        for x in ['Remv nginx','Inst docker.io [24] (upd)','Inst unrelated (1)','']:
            self.assertFalse(allowed_apt(x))
    def test_apt_refuses_pending_changes_even_with_expected_packages(self):
        plan = 'Inst docker.io (1)\nInst docker-compose-v2 (2)\n'
        self.assertTrue(allowed_apt(plan + 'Conf docker.io (1)\nConf docker-compose-v2 (2)'))
        for extra in ('Conf nginx (3)', 'Conf runc (1)', 'Inst runc [1] (2)',
                      'Inst docker.io (4)', 'Conf docker.io (9)', 'Remv nginx',
                      'Purg apache2', 'Inst containerd (', 'Conf docker.io'):
            with self.subTest(extra=extra):
                self.assertFalse(allowed_apt(plan + extra))

    def test_apt_ubuntu_metadata_and_conf_order(self):
        engine = 'docker.io (29.1.3-0ubuntu3~24.04.2 Ubuntu:24.04/noble-updates [amd64])'
        compose = 'docker-compose-v2 (2.40.3+ds1-0ubuntu1~24.04.1 Ubuntu:24.04/noble-updates [amd64])'
        start = f'Inst {engine}\nInst {compose}\n'
        finish = f'Conf {engine}\nConf {compose}\n'
        self.assertTrue(allowed_apt(start + finish))
        self.assertFalse(allowed_apt(finish + start))
        self.assertFalse(allowed_apt(start + finish + f'Conf {engine}'))

    def test_stream(self):
        import hashlib
        with tempfile.TemporaryDirectory() as d:
            p=Path(d)/'archive'
            for blob in (b'a',b'bad'):
                with self.assertRaises(ValueError):receive(io.BytesIO(blob),p,3,hashlib.sha256(b'yes').hexdigest())
                self.assertFalse(p.exists())
            receive(io.BytesIO(b'yes'),p,3,hashlib.sha256(b'yes').hexdigest())
            with self.assertRaises(FileExistsError):receive(io.BytesIO(b'bad'),p,3,'')
            self.assertEqual(p.read_bytes(),b'yes')
    def test_ownership(self):
        k='f'*32
        self.assertTrue(owned({'io.vorkiri.install':k},k))
        for v in [None,{}, {'io.vorkiri.install':'a'*32}]: self.assertFalse(owned(v,k))

    def test_closed_then_exact_bindings(self):
        import yaml
        from deploy import layout
        base=Path(__file__).with_name('compose.yaml').read_text(encoding='utf8')
        key='e'*32
        for live in (False,True):
            doc=yaml.safe_load(layout(base,key,live))
            self.assertTrue(doc['networks']['default']['internal'])
            for network in doc['networks'].values():self.assertTrue(owned(network['labels'],key))
            for service,body in doc['services'].items():
                self.assertTrue(owned(body['labels'],key))
                self.assertEqual(body.get('ports',[]),{'rtc':['0.0.0.0:7881:7881/tcp','0.0.0.0:7882:7882/udp'],'edge':['0.0.0.0:18443:18443/tcp']}.get(service,[]) if live else [])
                if service in ('pg','api'): self.assertNotIn('ingress',body.get('networks',[]))

    def test_partial_pull_cleanup_only_our_references(self):
        import contextlib, deploy
        from unittest.mock import patch
        key = 'a'*32
        tag = 'vorkiri-pg:' + key
        pg = 'postgres@sha256:e36f9d7e8a6e720033ec2c0e2592d0bcbdd805a9dc76f03345ff107388c4af79'
        pg_id = 'sha256:3489980cd9c3fb65e251bedfaf4d04da2c088b63580c2c161c03bca50c589938'
        api = 'vorkiri-api:' + key
        images = {
            pg_id: dict(RepoTags=[tag], RepoDigests=[pg]),
            'sha256:'+'1'*64: dict(RepoTags=[api], Config={'Labels':{deploy.LABEL:key}}),
            'sha256:'+'2'*64: dict(RepoTags=['foreign:keep'], RepoDigests=['other@'+pg.split('@')[1]]),
            'sha256:'+'3'*64: dict(RepoTags=['vorkiri-rtc:'+key], RepoDigests=[]),
            'sha256:'+'4'*64: dict(RepoTags=[], RepoDigests=[pg]),
        }
        removed = []
        def command(*args):
            if 'image' in args and 'ls' in args: return '\n'.join(images)
            if 'rm' in args:
                self.assertNotIn('-f', args)
                removed.append(args[-1])
                for doc in images.values():
                    if args[-1] in doc['RepoTags']: doc['RepoTags'].remove(args[-1])
            return ''
        with tempfile.TemporaryDirectory() as d, contextlib.chdir(d):
            parent = Path.cwd()
            root = parent/'instance'
            root.mkdir()
            (root/'install.id').write_text(key)
            (root/'loading').write_text(key)
            def local(name): return parent if name == '/opt' else Path(name)
            with patch.multiple(deploy, ROOT=root, Path=local, run=command, units=lambda k:{},
                                descriptor=lambda kind, ident: images[ident]):
                chdir = deploy.os.chdir
                with patch.object(deploy.os, 'chdir', lambda p: chdir(local(p))):
                    deploy.rollback(key)
            self.assertFalse(root.exists())
            self.assertCountEqual(removed, [tag, api, pg])

    def test_docker29_pull_failure_and_safe_retry(self):
        import deploy
        from unittest.mock import patch
        key = 'b'*32
        for role, full in deploy.SOURCES.items():
            ref = full.removeprefix('docker.io/').removeprefix('library/')
            ident = ref.split('@')[1]
            for extra in ('', 'foreign:keep', 'other@' + ident, 'wrong-layer'):
                if extra == 'wrong-layer' and role != 'base':
                    continue
                with self.subTest(role=role, extra=extra):
                    doc = dict(RepoTags=[ref], RepoDigests=[ref], RootFS={'Layers':[deploy.BASE_DIFF]})
                    if extra == 'wrong-layer':
                        doc['RootFS']['Layers'] = []
                    elif extra:
                        doc['RepoDigests' if '@' in extra else 'RepoTags'].append(extra)
                    engine = {ident:doc}
                    removed = []
                    def run(*args):
                        cmd = args[len(deploy.DOCKER):]
                        if cmd[:2] == ('image', 'ls'):
                            return '\n'.join(engine)
                        if cmd == ('network', 'ls', '--format', '{{.Name}}'):
                            return 'bridge host none'
                        if cmd in (('ps', '-aq'), ('volume', 'ls', '-q')):
                            return ''
                        self.assertEqual(cmd, ('image', 'rm', ref))
                        removed.append(ref)
                        engine.pop(ident)
                        return ''
                    with patch.multiple(deploy, run=run, descriptor=lambda kind, i: engine[i]):
                        deploy.remove_images(key)
                        self.assertEqual(removed, [] if extra else [ref])
                        if not extra:
                            with patch.object(deploy.shutil, 'disk_usage') as disk:
                                disk.return_value.free = 8192*1024**2
                                deploy.check_empty()

    def test_reject_foreign_and_committed_cleanup(self):
        import deploy,os
        from unittest.mock import patch
        old=os.getcwd()
        with tempfile.TemporaryDirectory() as d,patch.object(deploy,'ROOT',Path(d).resolve()),patch.object(deploy,'run',side_effect=AssertionError('unexpected command')):
            try:
                root=Path(d)
                (root/'install.id').write_text('b'*32)
                with self.assertRaises(ValueError):deploy.rollback('a'*32)
                (root/'committed').touch()
                deploy.rollback('b'*32)
                self.assertTrue((root/'committed').exists())
            finally:os.chdir(old)

    def test_validate_rejects_tampered_config(self):
        from deploy import validate
        for value in ('0.0.0.0','224.0.0.1','169.254.1.1','255.255.255.255'):
            with self.assertRaises(ValueError):validate(value,'work','lite',False,True)
