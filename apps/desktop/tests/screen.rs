//! Disposable room only; no desktop, camera, speaker or microphone access.
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use futures::StreamExt;
use livekit::{
    e2ee::{
        E2eeOptions, EncryptionType,
        key_provider::{KeyProvider, KeyProviderOptions},
    },
    options::{TrackPublishOptions, VideoEncoding},
    prelude::*,
    webrtc::{
        prelude::{I420Buffer, RtcVideoSource, VideoFrame, VideoResolution, VideoRotation},
        rtp_parameters::DegradationPreference,
        video_frame::VideoFormatType,
        video_source::native::NativeVideoSource,
        video_stream::native::NativeVideoStream,
    },
};
use sivryn_client_core::pilot;
use sivryn_media::codec::{self, CodecChoice, HardwareEncoders};
use sivryn_protocol::media::{ScreenShareLimits, VideoCodec};
use tokio::time::{Duration, timeout};
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "requires a fresh isolated screen fixture"]
async fn encrypted_pattern() {
    sivryn_client_core::server_profile::activate().unwrap();
    let input = std::fs::read_to_string(std::env::var_os("VK_CODE_FILE").unwrap()).unwrap();
    let parts: Vec<_> = input.trim().split('.').collect();
    let role = parts[1];
    pilot::configure(role, URL_SAFE_NO_PAD.decode(parts[2]).unwrap()).unwrap();
    let mut opts = RoomOptions::default();
    opts.adaptive_stream = false;
    opts.dynacast = true;
    let key = URL_SAFE_NO_PAD.decode(std::env::var("VK_FIXTURE_KEY").unwrap()).unwrap();
    opts.encryption = Some(E2eeOptions {
        encryption_type: EncryptionType::Gcm,
        key_provider: KeyProvider::with_shared_key(KeyProviderOptions::default(), key),
    });
    let Ok((room, mut ev)) = Room::connect(
        &pilot::endpoint().replacen("https://", "wss://", 1),
        &std::env::var("VK_ROOM_TICKET").unwrap(),
        opts,
    )
    .await
    else {
        panic!("fixture join")
    };
    room.e2ee_manager().set_enabled(true);
    if role == "Host" {
        let limits = ScreenShareLimits {
            max_width: 1280,
            max_height: 720,
            max_fps: 30,
            max_bitrate_bps: 3_000_000,
            ..Default::default()
        };
        let mode = std::env::var("VK_MODE").unwrap();
        let (c, options) = if mode == "new" || mode == "fallback" {
            let hw = if mode == "new" { HardwareEncoders::detect() } else { HardwareEncoders::default() };
            sivryn_media::screen::publish_options(&limits, sivryn_protocol::media::ContentHint::Detail, hw)
        } else {
            let c = match mode.as_str() {
                "old" => codec::choose(
                    &limits.codec_preference,
                    HardwareEncoders::detect(),
                    &[VideoCodec::Av1, VideoCodec::H264],
                ),
                "h264" => CodecChoice { codec: VideoCodec::H264, hardware: true },
                "sw264" => CodecChoice { codec: VideoCodec::H264, hardware: false },
                "vp8" => CodecChoice { codec: VideoCodec::Vp8, hardware: false },
                _ => panic!(),
            };
            let options = TrackPublishOptions {
                source: TrackSource::Screenshare,
                video_codec: c.livekit_codec(),
                video_encoder: c.encoder_backend(),
                video_encoding: Some(VideoEncoding { max_bitrate: 3_000_000, max_framerate: 30. }),
                scalability_mode: c.scalability_mode(),
                simulcast: mode == "old" && c.simulcast(),
                degradation_preference: Some(DegradationPreference::MaintainResolution),
                ..Default::default()
            };
            (c, options)
        };
        let source = NativeVideoSource::new(VideoResolution { width: 1280, height: 720 }, true);
        let track = LocalVideoTrack::create_video_track("screen", RtcVideoSource::Native(source.clone()));
        eprintln!("{role} {c:?} simulcast={}", options.simulcast);
        let p = room.local_participant();
        let Ok(Ok(publication)) =
            timeout(Duration::from_secs(12), p.publish_track(LocalTrack::Video(track), options)).await
        else {
            panic!("fixture publish")
        };
        let start = std::time::Instant::now();
        let mut clock = tokio::time::interval(Duration::from_millis(50));
        for n in 0..142 {
            clock.tick().await;
            let mut buf = I420Buffer::new(1280, 720);
            let (stride, _, _) = buf.strides();
            let (y, u, v) = buf.data_mut();
            u.fill(128);
            v.fill(128);
            for row in y.chunks_mut(stride as usize) {
                let (l, r) = row.split_at_mut(640);
                l.fill(if n % 20 < 10 { 208 } else { 40 });
                r.fill(if n % 20 < 10 { 40 } else { 208 });
            }
            let mut frame = VideoFrame::new(VideoRotation::VideoRotation0, buf);
            frame.timestamp_us = start.elapsed().as_micros() as i64;
            source.capture_frame(&frame);
        }
        let _ = p.unpublish_track(&publication.sid()).await;
        eprintln!("{role} SENT");
    } else {
        let mut dark = 0;
        let mut light = 0;
        let mut total = 0;
        let _ = timeout(Duration::from_secs(19), async {
            while let Some(event) = ev.recv().await {
                if let RoomEvent::TrackSubscribed { track: RemoteTrack::Video(track), publication, .. } = event {
                    assert_eq!(publication.source(), TrackSource::Screenshare);
                    eprintln!("{role} SUBSCRIBED");
                    let mut stream = NativeVideoStream::new(track.rtc_track());
                    while let Some(f) = stream.next().await {
                        let (w, h) = (f.buffer.width(), f.buffer.height());
                        if w < 64 || h < 36 {
                            continue;
                        }
                        let mut data = vec![0; (w * h * 4) as usize];
                        f.buffer.to_argb(VideoFormatType::ABGR, &mut data, w * 4, w as i32, h as i32);
                        let i = (h / 2 * w * 4 + w) as usize;
                        let (l, r) = (data[i], data[i + (2 * w) as usize]);
                        total += 1;
                        if total == 1 {
                            eprintln!("{role} {w}x{h}");
                        }
                        if l > 170 && r < 90 {
                            light += 1
                        }
                        if r > 170 && l < 90 {
                            dark += 1
                        }
                        if light >= 10 && dark >= 10 {
                            break;
                        }
                    }
                    break;
                }
            }
        })
        .await;
        eprintln!("{role} decoded={total} left={light} right={dark}");
        let _ = room.close().await;
        assert!(light >= 10 && dark >= 10);
        eprintln!("{role} PATTERN_OK");
        return;
    }
    let _ = room.close().await;
}
