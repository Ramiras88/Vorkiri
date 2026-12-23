// Test-only, in-memory recovery client. The transport never receives a device or a key.
use std::cell::OnceCell;
use std::io::{self, BufRead, Read, Write};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sivryn_crypto::{Incoming, MlsDevice};
use sivryn_protocol::model::{Attachment, HistoryKey, Message, MessageContent, MessageKind};
use sivryn_protocol::{ChannelId, DeviceId, FileId, MessageId, UserId};

use crate::{files, history};

#[test]
fn offline_recovery() -> Check<()> {
    let ids = Ids { channel: ChannelId::new(), host: UserId::new(), friend: UserId::new() };
    let stored = OnceCell::new();
    let message = |packet: &Packet, author_id| Message {
        id: MessageId::new(),
        channel_id: ids.channel,
        author_id,
        sender_device_id: DeviceId::new(),
        kind: MessageKind::Message,
        target_id: None,
        epoch: packet.epoch,
        ciphertext: packet.ciphertext.clone(),
        history: Some(packet.history.clone()),
        created_at: chrono::Utc::now(),
    };
    let count = recover(
        ids,
        |upload| {
            stored.set(upload.blob.clone()).map_err(|_| "duplicate upload")?;
            Ok(Uploaded { file: FileId::new() })
        },
        |post| Ok(Restored { message: message(post, ids.host), blob: stored.get().ok_or("missing upload")?.clone() }),
        |reply| Ok(Delivered { message: message(reply, ids.friend) }),
    )?;
    assert!(count == FILE_BYTES);
    Ok(())
}

// Only static diagnostics can reach libtest, including on malformed input.
type Check<T> = Result<T, &'static str>;
const FILE_BYTES: usize = 16 * 1024;

#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ids {
    channel: ChannelId,
    host: UserId,
    friend: UserId,
}

#[derive(Serialize)]
struct Blob {
    blob: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Uploaded {
    file: FileId,
}

#[derive(Serialize)]
struct Packet {
    epoch: u64,
    ciphertext: String,
    history: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Restored {
    message: Message,
    blob: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Delivered {
    message: Message,
}

#[derive(Serialize)]
struct Receipt {
    ok: bool,
    bytes: usize,
}

fn receive<T: DeserializeOwned>() -> Check<T> {
    let mut line = String::new();
    io::stdin().lock().take(128 * 1024).read_line(&mut line).map_err(|_| "input failed")?;
    if !line.ends_with('\n') {
        return Err("missing or oversized input line");
    }
    serde_json::from_str(&line).map_err(|_| "invalid lab input")
}

fn emit(value: &impl Serialize) -> Check<()> {
    let line = serde_json::to_string(value).map_err(|_| "output encoding failed")?;
    let mut out = io::stdout().lock();
    writeln!(out, "VKLAB {line}").and_then(|_| out.flush()).map_err(|_| "output failed")
}

fn exchange<T: Serialize, R: DeserializeOwned>(request: &T) -> Check<R> {
    emit(request)?;
    receive()
}

#[test]
#[ignore = "requires the synthetic recovery lab's stdin/stdout protocol"]
fn round_trip() -> Check<()> {
    if std::env::var("VK_RECOVERY_LAB").as_deref() != Ok("synthetic-only") {
        return Err("synthetic recovery lab not enabled");
    }
    let bytes = recover(receive()?, exchange, exchange, exchange)?;
    emit(&Receipt { ok: true, bytes })
}

fn application(device: &mut MlsDevice, channel: ChannelId, ciphertext: &str) -> Check<MessageContent> {
    match device.process(channel, ciphertext) {
        Ok(Incoming::Message(content)) => Ok(content),
        _ => Err("expected MLS application message"),
    }
}

fn setup(ids: Ids) -> Check<(MlsDevice, MlsDevice, HistoryKey, HistoryKey)> {
    let Ids { channel, host, friend } = ids;
    if host == friend || host.0.is_nil() || friend.0.is_nil() || channel.0.is_nil() {
        return Err("invalid lab identities");
    }
    let mut expected = [host.to_string(), friend.to_string()];
    let mut host = MlsDevice::new(&expected[0]).map_err(|_| "host creation failed")?;
    let mut friend = MlsDevice::new(&expected[1]).map_err(|_| "friend creation failed")?;
    host.create_group(channel).map_err(|_| "group creation failed")?;
    let packages = friend.key_packages(1).map_err(|_| "key package failed")?;
    let pending = host.add_members(channel, &packages).map_err(|_| "add member failed")?;
    let epoch = host.confirm_commit(channel).map_err(|_| "commit failed")?;
    let welcome = pending.welcome.as_deref().ok_or("missing welcome")?;
    let joined = friend.join(channel, welcome, &pending.ratchet_tree).map_err(|_| "join failed")?;
    expected.sort();
    if joined != epoch || host.member_identities(channel) != expected || friend.member_identities(channel) != expected {
        return Err("group membership mismatch");
    }

    // The friend retains only the key received through its own MLS device.
    let host_key = history::new_key();
    let handoff = MessageContent { history_keys: vec![host_key.clone()], ..Default::default() };
    let (_, encrypted) = host.encrypt(channel, &handoff).map_err(|_| "key handoff failed")?;
    let mut received = application(&mut friend, channel, &encrypted)?;
    if received != handoff {
        return Err("history key handoff mismatch");
    }
    let friend_key = received.history_keys.pop().ok_or("missing history key")?;
    Ok((host, friend, host_key, friend_key))
}

impl Packet {
    fn seal(
        sender: &mut MlsDevice,
        key: &HistoryKey,
        channel: ChannelId,
        author: UserId,
        content: &MessageContent,
    ) -> Check<Self> {
        let history =
            history::seal(key, channel, author, MessageKind::Message, None, content).ok_or("history seal failed")?;
        let (epoch, ciphertext) = sender.encrypt(channel, content).map_err(|_| "MLS seal failed")?;
        Ok(Self { epoch, ciphertext, history })
    }

    fn verify(
        &self,
        receiver: &mut MlsDevice,
        key: &HistoryKey,
        channel: ChannelId,
        author: UserId,
        msg: &Message,
        expected: &MessageContent,
    ) -> Check<MessageContent> {
        // Never derive the expected context from the API response.
        if msg.channel_id != channel
            || msg.author_id != author
            || msg.kind != MessageKind::Message
            || msg.target_id.is_some()
            || msg.id.0.is_nil()
            || msg.sender_device_id.0.is_nil()
            || msg.epoch != self.epoch
            || receiver.epoch(channel) != Some(self.epoch)
            || msg.ciphertext != self.ciphertext
            || msg.history.as_ref() != Some(&self.history)
        {
            return Err("message context or stored packet mismatch");
        }
        let live = application(receiver, channel, &msg.ciphertext)?;
        let sealed = msg.history.as_deref().ok_or("missing history")?;
        let archived = history::open(std::slice::from_ref(key), sealed, channel, author, MessageKind::Message, None)
            .ok_or("history open failed")?;
        if &live != expected || archived != live {
            return Err("message content mismatch");
        }
        Ok(live)
    }
}

fn recover(
    ids: Ids,
    upload: impl FnOnce(&Blob) -> Check<Uploaded>,
    restore: impl FnOnce(&Packet) -> Check<Restored>,
    deliver: impl FnOnce(&Packet) -> Check<Delivered>,
) -> Check<usize> {
    let (mut host, friend, host_key, friend_key) = setup(ids)?;
    let mut plain = vec![0u8; FILE_BYTES];
    getrandom::fill(&mut plain).map_err(|_| "synthetic bytes failed")?;
    let (key, encrypted) = files::encrypt(&plain);
    let Uploaded { file } = upload(&Blob { blob: STANDARD.encode(&encrypted) })?;
    if file.0.is_nil() {
        return Err("missing file id");
    }
    let content = MessageContent {
        body: "Synthetic attachment".into(),
        attachments: vec![Attachment {
            file_id: file,
            name: "synthetic.bin".into(),
            mime: "application/octet-stream".into(),
            size: plain.len() as u64,
            key,
            width: None,
            height: None,
            duration_ms: None,
            thumbnail: None,
        }],
        ..Default::default()
    };
    let post = Packet::seal(&mut host, &host_key, ids.channel, ids.host, &content)?;

    // Keep only in-memory snapshots across the external restore boundary.
    let snapshots = (host.export(), friend.export());
    drop((host, friend));
    let Restored { message, blob } = restore(&post)?;
    let mut host = MlsDevice::import(&snapshots.0).map_err(|_| "host restore failed")?;
    let mut friend = MlsDevice::import(&snapshots.1).map_err(|_| "friend restore failed")?;
    drop(snapshots);
    let received = post.verify(&mut friend, &friend_key, ids.channel, ids.host, &message, &content)?;
    let [attachment] = received.attachments.as_slice() else { return Err("expected one attachment") };
    let restored = STANDARD.decode(blob).map_err(|_| "invalid blob encoding")?;
    if attachment.file_id != file || restored != encrypted {
        return Err("restored attachment mismatch");
    }
    let decoded = files::decrypt(&attachment.key, &restored).map_err(|_| "attachment decrypt failed")?;
    if decoded != plain || attachment.size != decoded.len() as u64 {
        return Err("attachment bytes mismatch");
    }

    let answer = MessageContent { body: "Synthetic receipt".into(), reply_to: Some(message.id), ..Default::default() };
    let reply = Packet::seal(&mut friend, &friend_key, ids.channel, ids.friend, &answer)?;
    let delivered = deliver(&reply)?.message;
    if delivered.id == message.id || delivered.sender_device_id == message.sender_device_id {
        return Err("reply identity mismatch");
    }
    reply.verify(&mut host, &host_key, ids.channel, ids.friend, &delivered, &answer)?;
    Ok(decoded.len())
}
