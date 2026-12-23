"""In-network load only: two/three real WebRTC peers, generated audio, no devices."""
import asyncio
import ipaddress
import json
import logging
import os
import secrets
import sys
import time
import traceback
import urllib.error
import urllib.request
from collections import Counter

import numpy as np
from livekit import rtc


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None


http = urllib.request.build_opener(urllib.request.ProxyHandler({}), NoRedirect())


def api(path, account=None, data=None):
    headers = {'Content-Type': 'application/json'}
    if account:
        headers['Authorization'] = 'Bearer ' + account['token']
    body = json.dumps(data).encode() if data is not None else None
    req = urllib.request.Request(base + path, data=body, headers=headers)
    with http.open(req, timeout=6) as response:
        raw = response.read()
        return json.loads(raw) if raw else None


def phase(name):
    print('PHASE', name, round(time.monotonic(), 3), flush=True)


def prepare(n):
    phase('register')
    info = api('/instance')
    assert info['name'] == 'VorkiriLiteLab' and info['registration'] == 'invite_only'
    creds = json.load(sys.stdin)
    a = api('/auth/'+creds['mode'], data=creds['owner'])
    guild = api('/guilds', a, {'name': 'Lab'+secrets.token_hex(4)})
    gid = guild['guild']['id']
    channel = next(c for c in guild['channels'] if c['kind'] == 'voice')
    path = '/channels/' + channel['id'] + '/voice'
    users = [a]
    for _ in range(n-1):
        invite = api('/guilds/'+gid+'/invites', a, {})['code']
        u = api('/auth/register', data={'username': 'p'+secrets.token_hex(6),
                'password': secrets.token_urlsafe(27), 'invite_code': invite})
        assert any(g['guild']['id'] == gid for g in api('/guilds', u))
        users.append(u)
    joins = [api(path + '/join', u, {}) for u in users]
    assert all(j['channel_id'] == channel['id'] and j['token'] and not j['e2ee'] for j in joins)
    print('INVITE_JOIN_OK', n, 'bitrate', joins[0]['audio_bitrate'], flush=True)
    return users, path, joins


async def test(n):
    users, path, joins = prepare(n)
    rooms = [rtc.Room() for _ in users]
    ids = [u['user']['id'] for u in users]
    counts = Counter()
    tasks, sources, tracks = [], [], []
    freq = [600, 900, 1200]
    rate = 48000
    tones = [rtc.AudioFrame((np.sin(np.arange(480)*(2*np.pi*f/rate))*9500).astype('<i2').tobytes(), rate, 1, 480) for f in freq]

    async def consume(stream, receiver, sender):
        try:
            async for event in stream:
                samples = np.frombuffer(event.frame.data, '<i2').astype(float)
                peak = np.argmax(abs(np.fft.rfft(samples))) * rate / len(samples)
                if samples.std() > 500 and abs(peak - freq[sender]) < 40:
                    counts[sender, receiver] += 1
        finally:
            await stream.aclose()

    def listen(room, receiver):
        @room.on('track_subscribed')
        def subscribed(track, pub, remote):
            if pub.source == rtc.TrackSource.SOURCE_MICROPHONE:
                stream = rtc.AudioStream(track, sample_rate=rate, num_channels=1)
                tasks.append(asyncio.create_task(consume(stream, receiver, ids.index(remote.identity))))

    async def drive(ticks):
        start = time.monotonic()
        for tick in range(ticks):
            for task in tasks:
                if task.done():
                    task.result()
            for index, src in enumerate(sources):
                await src.capture_frame(tones[index])
            await asyncio.sleep(max(0, start+(tick+1)/100-time.monotonic()))

    phase('connect')
    try:
        for i, room in enumerate(rooms):
            listen(room, i)
            await room.connect('ws://172.29.231.4:7880', joins[i]['token'], rtc.RoomOptions(connect_timeout=10))
            assert room.local_participant.identity == ids[i]
        for i, room in enumerate(rooms):
            src = rtc.AudioSource(rate, 1, queue_size_ms=80)
            sources.append(src)
            track = rtc.LocalAudioTrack.create_audio_track('mic', src)
            opt = rtc.TrackPublishOptions(source=rtc.TrackSource.SOURCE_MICROPHONE, dtx=False)
            await room.local_participant.publish_track(track, opt)
            tracks.append(track)
        await drive(200)
        paths = [(a, b) for a in range(n) for b in range(n) if a != b]
        assert len(tasks) == len(paths)
        snap = await asyncio.to_thread(api, path, users[0])
        assert {p['user_id'] for p in snap['participants']} == set(ids)
        phase('voice')
        for window in range(duration // 10):
            before = counts.copy()
            await drive(1000)
            delta = counts - before
            frames = [delta[p] for p in paths]
            print('WINDOW', window, json.dumps(frames), flush=True)
            assert all(value >= 900 for value in frames)
            assert all(room.isconnected() for room in rooms)
        phase('mute')
        tracks[0].mute()
        await drive(60)
        before = counts.copy()
        await drive(100)
        assert all(counts[p] == before[p] if p[0] == 0 else counts[p] > before[p]+60 for p in paths)
        tracks[0].unmute()
        await drive(40)
        before = counts.copy()
        await drive(150)
        assert all(counts[p] > before[p]+100 for p in paths)
        print('MUTE_RESUME_OK', flush=True)
    finally:
        phase('disconnect')
        for task in tasks:
            task.cancel()
        await asyncio.gather(*tasks, return_exceptions=True)
        for room in rooms:
            if room.isconnected():
                await room.disconnect()
        for src in sources:
            await src.aclose()
    print('PASS', n, flush=True)


if __name__ == '__main__':
    if not __debug__ or os.getuid() == 0 or sys.argv[1] not in ('2', '3'):
        raise SystemExit('Only for an isolated unprivileged peer process')
    duration = int(sys.argv[3]) if len(sys.argv) > 3 else 20
    assert duration in (20, 600)
    addr = ipaddress.ip_address(sys.argv[2])
    assert addr in ipaddress.ip_network('172.29.231.0/28')
    base = f'http://{addr}:8080/api/v1'
    logging.disable(logging.CRITICAL)
    try:
        asyncio.run(asyncio.wait_for(test(int(sys.argv[1])), duration + 90))
    except Exception as exc:
        print('FAIL', type(exc).__name__, getattr(exc, 'code', ''),
              [f.lineno for f in traceback.extract_tb(exc.__traceback__) if f.filename == __file__])
        raise SystemExit(1) from None
