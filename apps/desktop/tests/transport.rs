//! Requires two disposable test processes. No capture, recording, speakers or microphones.
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use futures::StreamExt;
use livekit::{
    options::TrackPublishOptions,
    prelude::*,
    webrtc::{
        audio_frame::AudioFrame,
        audio_source::{AudioSourceOptions, native::NativeAudioSource},
        audio_stream::native::NativeAudioStream,
    },
};
use sivryn_client_core::{ApiClient, pilot, protocol::model::ChannelKind};
use tokio::time::{Duration, timeout};

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "opt-in pilot; run both participants simultaneously"]
async fn synthetic_audio() {
    sivryn_client_core::server_profile::activate().unwrap();
    let input = std::fs::read_to_string(std::env::var_os("VK_CODE_FILE").expect("code file")).unwrap();
    let parts: Vec<_> = input.trim().split('.').collect();
    let role = parts[1];
    let (hz, expected) = if role == "Host" { (600., 900.) } else { (900., 600.) };
    pilot::configure(role, URL_SAFE_NO_PAD.decode(parts[2]).unwrap()).unwrap();
    let mut api = ApiClient::new(pilot::endpoint()).unwrap();
    api.login(role, parts[3]).await.expect("pilot login");
    let guild = api.guilds().await.unwrap().remove(0);
    let voice = guild.channels.iter().find(|c| c.kind == ChannelKind::Voice).unwrap();
    let join = api.join_voice(voice.id).await.expect("join ticket");
    let Ok((room, mut events)) = Room::connect(&join.livekit_url, &join.token, RoomOptions::default()).await else {
        panic!("RTC join failed")
    };
    let source = NativeAudioSource::new(AudioSourceOptions::default(), 48000, 1, 0);
    let track = LocalAudioTrack::create_audio_track("test-tone", RtcAudioSource::Native(source.clone()));
    let participant = room.local_participant();
    let publish = participant.publish_track(
        LocalTrack::Audio(track),
        TrackPublishOptions { source: TrackSource::Microphone, ..Default::default() },
    );
    let Ok(Ok(_)) = timeout(Duration::from_secs(18), publish).await else { panic!("publish failed") };
    eprintln!("{role} PUBLISHED");
    let tx = tokio::spawn(async move {
        let data: Vec<i16> =
            (0..480).map(|i| (6400.0 * (std::f64::consts::TAU * hz * i as f64 / 48000.).sin()) as i16).collect();
        let frame = AudioFrame { data: data.into(), sample_rate: 48000, num_channels: 1, samples_per_channel: 480 };
        let mut clock = tokio::time::interval(Duration::from_millis(10));
        for _ in 0..800 {
            clock.tick().await;
            source.capture_frame(&frame).await.unwrap();
        }
    });
    let received = timeout(Duration::from_secs(19), async {
        let mut matched = 0;
        while let Some(event) = events.recv().await {
            if let RoomEvent::TrackSubscribed { track: RemoteTrack::Audio(track), .. } = event {
                let mut stream = NativeAudioStream::new(track.rtc_track(), 48000, 1);
                while let Some(frame) = stream.next().await {
                    let crossings = frame.data.windows(2).filter(|x| x[0] <= 0 && x[1] > 0).count();
                    let observed = 48000. * crossings as f64 / frame.data.len() as f64;
                    if frame.data.iter().any(|v| v.unsigned_abs() > 800) && (observed - expected).abs() <= 102. {
                        matched += 1;
                    }
                    if matched >= 100 {
                        break;
                    }
                }
                break;
            }
        }
        matched
    })
    .await
    .unwrap_or_default();
    tx.await.unwrap();
    let _ = room.close().await;
    api.logout().await.unwrap();
    eprintln!("{role} expected={expected}Hz matched_frames={received}");
    assert!(received >= 100);
    eprintln!("{role} AUDIO_OK");
}
