//! Inspection and explicitly confirmed first installation of a single owner-selected VPS using Windows OpenSSH.
//! No user command, login secret, remote output or account name in diagnostics.
use base64::{Engine, engine::general_purpose::STANDARD};
use sivryn_client_core::provision::{
    Access, AttemptId, Method, Phase, Port, Preflight, Provision, Target, ed25519_host_digest,
};
use std::{net::IpAddr, path::PathBuf, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    time::timeout,
};

const UNAVAILABLE: &str = "Не удалось запустить Windows OpenSSH. Проверьте установку клиента SSH.";
const HOST: &str = "Нет ответа с ключом ED25519. Проверьте адрес и порт SSH.";
const MISMATCH: &str = "Отпечаток хоста не совпадает. Вход отменён. Сверьте ключ у провайдера.";
const LOGIN: &str = "Не удалось проверить VPS. Проверьте доступ по ключу id_ed25519 и адрес сервера.";
const INVALID: &str = "Неполный ответ VPS. Установка недоступна.";
const LIMIT: usize = 4096;
type Check<T> = Result<T, &'static str>;

// Fixed input only. Read a bounded set of facts; do not activate Docker via a dormant socket.
const INSPECT: &str = r#"set -eu
export LC_ALL=C PATH=/usr/sbin:/usr/bin:/sbin:/bin
os=$(awk -F= '$1=="ID" {gsub(/\"/,"",$2);print $2}' /etc/os-release)
ver=$(awk -F= '$1=="VERSION_ID" {gsub(/\"/,"",$2);print $2}' /etc/os-release)
arch=$(uname -m)
uid=$(id -u)
user=$(id -un)
cpu=$(nproc)
ram=$(awk '/^MemTotal:/ {print int($2/1024)}' /proc/meminfo)
avail=$(awk '/^MemAvailable:/ {print int($2/1024)}' /proc/meminfo)
disk=$(df -Pm /opt | awk 'NR==2 {print $4}')
dirs=0
for d in /opt/vorkiri /srv/vorkiri /root/vorkiri-pilot /opt/sivryn /srv/sivryn \
         /opt/vorkiri-lite-lab /opt/vklite27-peers /opt/vorkiri-recovery /opt/vkrecover28; do
 if [ -e "$d" ] || [ -L "$d" ]; then dirs=1; fi
done
mark_existing() {
 if printf '%s\n' "$1" | grep -Ei "$2" >/dev/null; then
  dirs=1
 else
  [ "$?" -eq 1 ] || exit 1
 fi
}
units=$(systemctl list-unit-files --no-pager --no-legend)
mark_existing "$units" '^(vorkiri|sivryn|vklite27|vkrecover28)'
ports=0
tcp=$(ss -H -tan '( sport = :18443 or sport = :7881 )')
udp=$(ss -H -uan 'sport = :7882')
if [ -n "$tcp$udp" ]; then ports=1; fi
docker=absent
if command -v docker >/dev/null; then
 docker=stopped
 if systemctl is-active --quiet docker.service && [ -S /var/run/docker.sock ]; then
  docker=unverified
  if names=$(docker -H unix:///var/run/docker.sock ps -a --format '{{.Names}}' 2>/dev/null); then
   pattern='vorkiri|sivryn|^vk1-|^(vklite27|vkrecover28)[_-]'
   mark_existing "$names" "$pattern"
   if volumes=$(docker -H unix:///var/run/docker.sock volume ls -q 2>/dev/null); then
    mark_existing "$volumes" "$pattern"
    docker=compose_missing
    if docker -H unix:///var/run/docker.sock compose version >/dev/null 2>&1; then docker=ready; fi
   fi
  fi
 fi
fi
printf 'VK1 %s %s %s %s %s %s %s %s %s %s %s %s %s\n' "$os" "$ver" "$arch" "$uid" "$user" "${SSH_CONNECTION##* }" "$cpu" "$ram" "$avail" "$disk" "$dirs" "$ports" "$docker"
"#;

#[derive(PartialEq, Eq, Clone, Copy)]
pub enum Docker {
    Absent,
    Stopped,
    Unverified,
    ComposeMissing,
    Ready,
}
impl Docker {
    pub fn label(self) -> &'static str {
        match self {
            Self::Absent => "Docker не установлен",
            Self::Stopped => "Служба Docker не активна",
            Self::Unverified => "Нет подтверждения доступа к Docker",
            Self::ComposeMissing => "Compose не найден",
            Self::Ready => "Docker и Compose доступны",
        }
    }
}
// Preview thresholds in MiB, not measured usage or authorization to deploy.
pub const STANDARD_RAM: u32 = PlanProfile::Standard.limits().total_mib() + 256;
pub const LITE_RAM: u32 = 896;
// MemAvailable already excludes occupied host RAM. Keep the same extra margin on either tier.
const AVAILABLE_MARGIN: u32 = 64;
pub const LITE_AVAILABLE: u32 = PlanProfile::Lite.limits().total_mib() + AVAILABLE_MARGIN;
pub const STANDARD_AVAILABLE: u32 = PlanProfile::Standard.limits().total_mib() + AVAILABLE_MARGIN;
pub const DISK_BUDGET: u32 = 4096;

pub struct ContainerLimits {
    pub pg_mib: u32,
    pub api_mib: u32,
    pub rtc_mib: u32,
    pub edge_mib: u32,
}
impl ContainerLimits {
    pub const fn total_mib(&self) -> u32 {
        self.pg_mib + self.api_mib + self.rtc_mib + self.edge_mib
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlanProfile {
    Lite,
    Standard,
}
impl PlanProfile {
    fn recommend(cpu: u32, ram: u32, available: u32, disk: u32) -> Option<Self> {
        if cpu == 0 || available > ram || disk < DISK_BUDGET {
            None
        } else if ram >= STANDARD_RAM && available >= STANDARD_AVAILABLE {
            Some(Self::Standard)
        } else if ram >= LITE_RAM && available >= LITE_AVAILABLE {
            Some(Self::Lite)
        } else {
            None
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Lite => "Облегчённый (Lite)",
            Self::Standard => "Стандартный (Standard)",
        }
    }
    pub const fn limits(self) -> ContainerLimits {
        match self {
            Self::Lite => ContainerLimits { pg_mib: 160, api_mib: 120, rtc_mib: 168, edge_mib: 32 },
            Self::Standard => ContainerLimits { pg_mib: 384, api_mib: 320, rtc_mib: 320, edge_mib: 128 },
        }
    }
}

pub struct Inspection {
    pub system: String,
    pub cpu: u32,
    pub ram: u32,
    pub available: u32,
    pub disk: u32,
    pub docker: Docker,
    pub flow: Provision,
    profile: Option<PlanProfile>,
    binding: Option<Binding>,
}
struct Binding {
    ip: std::net::Ipv4Addr,
    blob: Vec<u8>,
    attempt: AttemptId,
    target: Target,
}
impl Inspection {
    pub fn installable(&self) -> bool {
        self.plan().is_some()
            && self.binding.as_ref().is_some_and(|b| &b.target == self.flow.target() && b.target.user == "root")
    }
    /// Only expose a preview after the full preflight, not just resource sizing.
    pub fn plan(&self) -> Option<PlanProfile> {
        self.profile.filter(|_| self.flow.phase() == Phase::Review)
    }
}
#[cfg(test)]
fn report(flow: Provision, id: &AttemptId, output: &[u8]) -> Check<Inspection> {
    parse_report(flow, id, output, None)
}
fn parse_report(mut flow: Provision, id: &AttemptId, output: &[u8], binding: Option<Binding>) -> Check<Inspection> {
    let text = std::str::from_utf8(output).map_err(|_| INVALID)?;
    if text.lines().count() != 1 || text.len() > 320 {
        return Err(INVALID);
    }
    let fields: Vec<_> = text.split_ascii_whitespace().collect();
    let ["VK1", os, version, arch, uid, user, port, cpu, ram, available, disk, dirs, ports, docker] = fields.as_slice()
    else {
        return Err(INVALID);
    };
    let target = flow.target();
    let num = |s: &str| s.parse::<u32>().map_err(|_| INVALID);
    let flag = |s: &str| match s {
        "0" => Ok(false),
        "1" => Ok(true),
        _ => Err(INVALID),
    };
    let (cpu, ram, available, disk) = (num(cpu)?, num(ram)?, num(available)?, num(disk)?);
    if cpu == 0
        || ram == 0
        || available > ram
        || num(port)? != target.port as u32
        || *user != target.user
        || (num(uid)? == 0) != (*user == "root")
    {
        return Err(INVALID);
    }
    let system = match (*os, *version, *arch) {
        ("ubuntu", "24.04", "x86_64") => Some("Ubuntu 24.04 · x64"),
        _ => None,
    };
    let docker = match *docker {
        "absent" => Docker::Absent,
        "stopped" => Docker::Stopped,
        "unverified" => Docker::Unverified,
        "compose_missing" => Docker::ComposeMissing,
        "ready" => Docker::Ready,
        _ => return Err(INVALID),
    };
    let root = *user == "root";
    let clear = root && !flag(dirs)?;
    let profile = PlanProfile::recommend(cpu, ram, available, disk);
    let bootstrap = docker == Docker::Absent && binding.is_some() && root;
    let preflight = Preflight {
        actual: target.clone(),
        access: if root { Access::Root } else { Access::Denied },
        new_install: true,
        instance_absent: clear,
        os_supported: system.is_some(),
        resources_sufficient: profile.is_some(),
        docker_ready: docker == Docker::Ready,
        docker_bootstrap: bootstrap,
        directory_free: clear,
        services_compatible: clear && (docker == Docker::Ready || bootstrap),
        ports_free: !flag(ports)? && !matches!(target.port, 18443 | 7881),
        publish: vec![Port::Tcp(18443), Port::Tcp(7881), Port::Udp(7882)],
    };
    flow.record_preflight(id, preflight).map_err(|_| INVALID)?;
    Ok(Inspection {
        system: system.unwrap_or("ОС вне проверенного списка").into(),
        cpu,
        ram,
        available,
        disk,
        docker,
        flow,
        profile,
        binding,
    })
}

fn tool(name: &str) -> Check<Command> {
    let root = PathBuf::from(std::env::var_os("SystemRoot").ok_or(UNAVAILABLE)?);
    if !root.is_absolute() {
        return Err(UNAVAILABLE);
    }
    let exe = root.join("System32").join("OpenSSH").join(name);
    let mut cmd = Command::new(exe);
    #[cfg(windows)]
    cmd.creation_flags(0x08000000);
    cmd.env_remove("SSH_AUTH_SOCK").env_remove("SSH_ASKPASS").env("SSH_ASKPASS_REQUIRE", "never");
    cmd.kill_on_drop(true).stdout(Stdio::piped()).stderr(Stdio::null());
    Ok(cmd)
}
async fn bounded(mut cmd: Command, script: Option<&'static str>, error: &'static str) -> Check<Vec<u8>> {
    cmd.stdin(if script.is_some() { Stdio::piped() } else { Stdio::null() });
    let mut child = cmd.spawn().map_err(|_| UNAVAILABLE)?;
    if let Some(script) = script {
        let mut input = child.stdin.take().ok_or(error)?;
        input.write_all(script.as_bytes()).await.map_err(|_| error)?;
    }
    let mut out = Vec::new();
    child.stdout.take().ok_or(error)?.take(LIMIT as u64 + 1).read_to_end(&mut out).await.map_err(|_| error)?;
    if out.len() > LIMIT || !child.wait().await.map_err(|_| error)?.success() {
        return Err(error);
    }
    Ok(out)
}
fn key_blob(bytes: &[u8]) -> Check<Vec<u8>> {
    let raw = std::str::from_utf8(bytes).map_err(|_| HOST)?;
    let parts: Vec<_> = raw.split_ascii_whitespace().collect();
    let ["vorkiri-vps", "ssh-ed25519", key] = parts.as_slice() else { return Err(HOST) };
    STANDARD.decode(key).map_err(|_| HOST)
}
struct PinnedFile {
    path: PathBuf,
    guard: Option<std::fs::File>,
}
impl PinnedFile {
    fn create() -> Check<Self> {
        let mut nonce = [0u8; 16];
        getrandom::fill(&mut nonce).map_err(|_| UNAVAILABLE)?;
        let path = std::env::temp_dir().join(format!("vorkiri-{:032x}.hosts", u128::from_le_bytes(nonce)));
        let file = std::fs::OpenOptions::new().write(true).create_new(true).open(&path).map_err(|_| UNAVAILABLE)?;
        Ok(Self { path, guard: Some(file) })
    }
    fn new(blob: &[u8]) -> Check<Self> {
        use std::io::{Read, Write};
        let mut hold = Self::create()?;
        let record = format!("vorkiri-vps ssh-ed25519 {}\n", STANDARD.encode(blob));
        let mut writer = hold.guard.take().ok_or(UNAVAILABLE)?;
        writer.write_all(record.as_bytes()).map_err(|_| UNAVAILABLE)?;
        // Win32 OpenSSH cannot read a hosts file while a write handle exists.
        drop(writer);
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.share_mode(1).custom_flags(0x00200000);
        }
        let mut locked = options.open(&hold.path).map_err(|_| UNAVAILABLE)?;
        if !locked.metadata().map_err(|_| UNAVAILABLE)?.is_file() {
            return Err(UNAVAILABLE);
        }
        let mut check = Vec::new();
        (&mut locked).take(record.len() as u64 + 1).read_to_end(&mut check).map_err(|_| UNAVAILABLE)?;
        if check != record.as_bytes() {
            return Err(MISMATCH);
        }
        hold.guard = Some(locked);
        Ok(hold)
    }
    fn option(&self) -> Check<String> {
        let s = self.path.to_str().ok_or(UNAVAILABLE)?.replace('\\', "/");
        if !self.path.is_absolute() || s.contains(['%', '$', '"', '\n', '\r']) || s.starts_with("//") {
            return Err(UNAVAILABLE);
        }
        Ok(format!("UserKnownHostsFile=\"{s}\""))
    }
}
impl Drop for PinnedFile {
    fn drop(&mut self) {
        drop(self.guard.take());
        let _ = std::fs::remove_file(&self.path);
    }
}
// Collect an untrusted public key using an isolated empty file. This connection
// cannot authenticate with a key/password, open a session or run a command.
// The resulting file is never supplied to an authenticated connection.
fn base_command(ip: IpAddr, port: u16, username: &str, file: &PinnedFile, options: &[&str]) -> Check<Command> {
    let mut cmd = tool("ssh.exe")?;
    cmd.args(["-F", "none", "-T"]);
    let password = options.contains(&"PreferredAuthentications=password");
    if password {
        // Win32 OpenSSH reads CONIN$ directly; stdin carries only the fixed protocol.
        #[cfg(windows)]
        cmd.creation_flags(0x00000010);
        cmd.args(["-o", "BatchMode=no", "-o", "PasswordAuthentication=yes", "-o", "NumberOfPasswordPrompts=1"]);
    }
    for opt in [
        "HostKeyAlias=vorkiri-vps",
        "HostKeyAlgorithms=ssh-ed25519",
        "GlobalKnownHostsFile=none",
        "UpdateHostKeys=no",
        "VerifyHostKeyDNS=no",
        "CheckHostIP=no",
        if password { "BatchMode=no" } else { "BatchMode=yes" },
        "IdentitiesOnly=yes",
        "IdentityAgent=none",
        if password { "PasswordAuthentication=yes" } else { "PasswordAuthentication=no" },
        "KbdInteractiveAuthentication=no",
        "ClearAllForwardings=yes",
        "ForwardAgent=no",
        "ConnectTimeout=7",
        "ConnectionAttempts=1",
        "HashKnownHosts=no",
    ]
    .iter()
    .chain(options)
    {
        cmd.arg("-o").arg(opt);
    }
    cmd.arg("-o").arg(file.option()?).arg("-p").arg(port.to_string()).arg("-l").arg(username).arg(ip.to_string());
    Ok(cmd)
}
fn public_only(ip: IpAddr, port: u16, user: &str, file: &PinnedFile) -> Check<Command> {
    let mut cmd = base_command(
        ip,
        port,
        user,
        file,
        &[
            "StrictHostKeyChecking=accept-new",
            "PreferredAuthentications=none",
            "PubkeyAuthentication=no",
            "IdentityFile=none",
            "HostbasedAuthentication=no",
            "SessionType=none",
        ],
    )?;
    cmd.stdin(Stdio::null()).stdout(Stdio::null());
    Ok(cmd)
}
async fn observe(ip: IpAddr, t: &Target) -> Check<Vec<u8>> {
    use std::io::Read;
    let mut isolated = PinnedFile::create()?;
    // The unauthenticated child needs to write this disposable observation.
    drop(isolated.guard.take());
    let status = public_only(ip, t.port, &t.user, &isolated)?.status().await.map_err(|_| UNAVAILABLE)?;
    // OpenSSH exits with 255 when the server requires authentication.
    if status.code() != Some(255) {
        return Err(HOST);
    }
    let mut out = Vec::new();
    std::fs::File::open(&isolated.path).map_err(|_| HOST)?.take(1025).read_to_end(&mut out).map_err(|_| HOST)?;
    if out.len() > 1024 {
        return Err(HOST);
    }
    key_blob(&out)
}
fn pinned_command(t: &Target, ip: IpAddr, file: &PinnedFile) -> Check<Command> {
    session_command(t, ip, file, "sh -se")
}
fn session_command(t: &Target, ip: IpAddr, file: &PinnedFile, remote: &'static str) -> Check<Command> {
    if !t.valid() || t.user.len() > 64 || (remote == RUNNER && t.user != "root") {
        return Err(INVALID);
    }
    let mut cmd = base_command(
        ip,
        t.port,
        &t.user,
        file,
        if t.method == Method::Password {
            &[
                "StrictHostKeyChecking=yes",
                "PreferredAuthentications=password",
                "IdentityFile=none",
                "PubkeyAuthentication=no",
            ]
        } else {
            &["StrictHostKeyChecking=yes", "PreferredAuthentications=publickey", "IdentityFile=~/.ssh/id_ed25519"]
        },
    )?;
    cmd.arg(remote);
    Ok(cmd)
}
async fn resolve_target(t: &Target) -> Check<IpAddr> {
    if !t.valid() || t.user.len() > 64 {
        return Err(INVALID);
    }
    // Resolve once. Never pass a range, alias, option or list of hosts to OpenSSH.
    let ip = tokio::net::lookup_host((t.host.as_str(), t.port)).await.map_err(|_| HOST)?.next().ok_or(HOST)?.ip();
    if ip.is_unspecified() || ip.is_multicast() || ip == IpAddr::V4(std::net::Ipv4Addr::BROADCAST) {
        return Err(HOST);
    }
    Ok(ip)
}

/// First contact only. The result is untrusted until compared out of band.
pub(crate) async fn preview_host(t: &Target) -> Check<(IpAddr, [u8; 32])> {
    timeout(Duration::from_secs(14), async {
        let ip = resolve_target(t).await?;
        let blob = observe(ip, t).await?;
        Ok((ip, ed25519_host_digest(&blob).ok_or(HOST)?))
    })
    .await
    .map_err(|_| HOST)?
}

async fn inspect(mut flow: Provision, id: AttemptId, preview_ip: Option<IpAddr>) -> Check<Inspection> {
    let t = flow.target();
    if !t.valid() || flow.phase() != Phase::VerifyingHost {
        return Err(INVALID);
    }
    // Use the address shown to the operator. Re-read the host key before any login.
    let ip = match preview_ip {
        Some(ip) => ip,
        None => resolve_target(t).await?,
    };
    let blob = observe(ip, t).await?;
    let observed = ed25519_host_digest(&blob).ok_or(HOST)?;
    flow.verify_host(&id, observed).map_err(|_| MISMATCH)?;
    let file = PinnedFile::new(&blob)?;
    let cmd = pinned_command(flow.target(), ip, &file)?;
    let error = match flow.target().method {
        Method::Password => "Проверьте логин, пароль и разрешение входа по паролю на VPS.",
        Method::Key => LOGIN,
    };
    let output = bounded(cmd, Some(INSPECT), error).await?;
    let binding = match ip {
        IpAddr::V4(ip) => Some(Binding { ip, blob, attempt: id.clone(), target: flow.target().clone() }),
        _ => None,
    };
    parse_report(flow, &id, &output, binding)
}
pub async fn check(flow: Provision, id: AttemptId, preview_ip: Option<IpAddr>) -> Check<Inspection> {
    let seconds = if flow.target().method == Method::Password { 120 } else { 22 };
    timeout(Duration::from_secs(seconds), inspect(flow, id, preview_ip))
        .await
        .map_err(|_| "Время проверки истекло. Повторите вручную.")?
}

// Versioned, fixed stdio protocol. No host, server name or credential ever becomes shell syntax.
const RUNNER: &str = r#"/usr/bin/python3 -IB -c 'import sys,json
s=sys.stdin.buffer
msg=json.loads(s.readline(524288))
f=msg["files"]
ns={"__name__":"vk_install"}
exec(compile(f["deploy.py"],"deploy.py","exec"),ns)
ns["provision"](msg["options"],f,s)'"#;
const PACKAGE: &str = "Комплект сервера отсутствует или повреждён. Установите Vorkiri Owner из проверенного источника.";
const FAILED: &str =
    "Установка не подтверждена. Проверьте состояние VPS перед повтором. Не удаляйте существующие данные.";
const CHANGED: &str = "Условия на VPS изменились или Docker не пуст. Повторите проверку на выделенном сервере.";
const ARCHIVE_LEN: u64 = 5510748;
const ARCHIVE_SHA: &str = "266fc5f6f1fcc3ecceaceae8545f8ac4933e52c08dbe7c8572c8031f3f02e1b7";
fn archive_path() -> Check<PathBuf> {
    Ok(std::env::current_exe().map_err(|_| PACKAGE)?.with_file_name("vorkiri-server.tar.gz"))
}
// Availability hint only. Installation still requires the digest of the opened file.
pub(crate) fn has_server_package() -> bool {
    archive_path()
        .is_ok_and(|path| path.symlink_metadata().is_ok_and(|meta| meta.is_file() && meta.len() == ARCHIVE_LEN))
}
fn archive() -> Check<std::fs::File> {
    use sha2::{Digest, Sha256};
    use std::io::{Read, Seek};
    let path = archive_path()?;
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.share_mode(1);
    }
    let mut f = opts.open(path).map_err(|_| PACKAGE)?;
    if f.metadata().map_err(|_| PACKAGE)?.len() != ARCHIVE_LEN {
        return Err(PACKAGE);
    }
    let mut buf = vec![0u8; 256 * 1024];
    let mut hash = Sha256::new();
    loop {
        let n = f.read(&mut buf).map_err(|_| PACKAGE)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    if hash.finalize().iter().map(|b| format!("{b:02x}")).collect::<String>() != ARCHIVE_SHA {
        return Err(PACKAGE);
    }
    f.rewind().map_err(|_| PACKAGE)?;
    Ok(f)
}
async fn line(out: &mut tokio::io::BufReader<tokio::process::ChildStdout>) -> Check<Vec<u8>> {
    use tokio::io::AsyncBufReadExt;
    let mut data = Vec::new();
    (&mut *out).take(136000).read_until(b'\n', &mut data).await.map_err(|_| FAILED)?;
    if data.pop() != Some(b'\n') {
        return Err(FAILED);
    }
    #[cfg(test)]
    if let Some(step) = data.strip_prefix(b"ERROR ") {
        if step.len() < 95 && step.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'.') {
            eprintln!("INSTALL_STAGE {}", String::from_utf8_lossy(step))
        }
    }
    Ok(data)
}
pub(crate) async fn install(info: Inspection, name: String, docker_consent: bool) -> Check<crate::handoff::Receipt> {
    timeout(Duration::from_secs(720), execute(info, name, docker_consent)).await.map_err(|_| FAILED)?
}
async fn execute(mut info: Inspection, name: String, docker_consent: bool) -> Check<crate::handoff::Receipt> {
    if !info.installable()
        || docker_consent != (info.docker == Docker::Absent)
        || sivryn_client_core::server_profile::id().is_some()
    {
        return Err(INVALID);
    }
    let name = name.trim();
    if name.is_empty()
        || name.chars().count() > 48
        || name.chars().any(|c| c.is_control() || matches!(c, '$' | '\\' | '"' | '\'' | '`' | '#'))
    {
        return Err("Выберите простое имя сервера без специальных символов.");
    }
    let tier = match info.plan().ok_or(INVALID)? {
        PlanProfile::Lite => "lite",
        PlanProfile::Standard => "standard",
    };
    let b = info.binding.take().ok_or(INVALID)?;
    let id = &b.attempt;
    info.flow.confirm_plan(id, docker_consent).map_err(|_| INVALID)?;
    let package = tokio::task::spawn_blocking(archive).await.map_err(|_| PACKAGE)??;
    let pin = PinnedFile::new(&b.blob)?;
    let mut cmd = session_command(&b.target, IpAddr::V4(b.ip), &pin, RUNNER)?;
    let trial = cfg!(test);
    #[cfg(test)]
    if std::env::var("VK_AUTHORIZED_INSTALL").as_deref() != Ok("temporary-three-ports") {
        return Err(INVALID);
    }
    let files = serde_json::json!({
        "deploy.py":include_str!("../../../packaging/server-setup/deploy.py"),
        "bootstrap.py":include_str!("../../../packaging/server-setup/bootstrap.py"),
        "backup.py":include_str!("../../../packaging/server-setup/backup.py"),
        "compose.yaml":include_str!("../../../packaging/server-setup/compose.yaml"),
        "standard.yaml":include_str!("../../../packaging/server-setup/standard.yaml"),
        "edge.conf":include_str!("../../../tools/lite/edge.conf"),
        "rtc.yaml":include_str!("../../../tools/lite/rtc.yaml"),
        "inspect.sh":INSPECT,
    });
    let mut frame = serde_json::to_vec(
        &serde_json::json!({"files":files,"options":[b.ip.to_string(),name,tier,docker_consent,trial,b.target.port]}),
    )
    .map_err(|_| INVALID)?;
    if frame.len() > 500000 {
        return Err(INVALID);
    }
    frame.push(b'\n');
    let mut child = cmd.stdin(Stdio::piped()).spawn().map_err(|_| UNAVAILABLE)?;
    let mut input = child.stdin.take().ok_or(FAILED)?;
    let mut out = tokio::io::BufReader::new(child.stdout.take().ok_or(FAILED)?);
    input.write_all(&frame).await.map_err(|_| CHANGED)?;
    if line(&mut out).await.map_err(|_| CHANGED)? != b"SEND" {
        return Err(CHANGED);
    }
    let mut file = tokio::fs::File::from_std(package);
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = file.read(&mut buf).await.map_err(|_| PACKAGE)?;
        if n == 0 {
            break;
        }
        input.write_all(&buf[..n]).await.map_err(|_| FAILED)?;
    }
    let raw = line(&mut out).await?;
    if !raw.starts_with(b"{") {
        return Err(FAILED);
    }
    let receipt = match crate::handoff::accept(&raw, b.ip).await {
        Ok(r) => r,
        Err(err) => {
            drop(input);
            let _ = timeout(Duration::from_secs(65), child.wait()).await;
            return Err(err);
        }
    };
    input.write_all(b"COMMIT\n").await.map_err(|_| FAILED)?;
    drop(input);
    if line(&mut out).await? != b"DONE" || !child.wait().await.map_err(|_| FAILED)?.success() {
        return Err(FAILED);
    }
    #[cfg(test)]
    crate::handoff::reopen(&receipt).await?;
    info.flow.installed(id).map_err(|_| INVALID)?;
    info.flow.owner_signed_in(id).map_err(|_| INVALID)?;
    Ok(receipt)
}

#[cfg(test)]
pub(crate) use tests::ready as fixture_report;
#[cfg(test)]
mod tests {
    use super::*;
    fn target() -> Target {
        Target { host: "host.example".to_owned(), port: 2233, user: "root".into(), method: Method::Key }
    }
    fn checked(target: Target, input: &str) -> Check<Inspection> {
        let mut f = Provision::new(target);
        let id = f.begin_check([5; 32]).unwrap();
        f.verify_host(&id, [5; 32]).unwrap();
        report(f, &id, input.as_bytes())
    }
    pub(crate) fn ready(input: &str) -> Check<Inspection> {
        checked(target(), input)
    }
    const LINE: &str = "VK1 ubuntu 24.04 x86_64 0 root 2233 1 2048 1500 6505 0 0 ready";
    #[test]
    fn resource_thresholds_for_review() {
        use PlanProfile::{Lite, Standard};
        for (facts, plan) in [
            ("961 600 6505", Some(Lite)),
            ("961 649 6505", Some(Lite)),
            ("896 544 4096", Some(Lite)),
            ("895 544 4096", None),
            ("896 543 4096", None),
            ("896 544 4095", None),
            ("1407 543 4096", None),
            ("1407 544 4096", Some(Lite)),
            ("1408 543 4096", None),
            ("2048 0 6505", None),
            ("1408 544 4096", Some(Lite)),
            ("2048 1215 4096", Some(Lite)),
            ("1408 1216 4096", Some(Standard)),
            ("1408 1408 4095", None),
        ] {
            let info = ready(&LINE.replace("2048 1500 6505", facts)).unwrap();
            let expected = if plan.is_some() { Phase::Review } else { Phase::Blocked };
            assert_eq!(info.flow.phase(), expected, "{facts}");
            assert_eq!(info.plan(), plan, "{facts}");
            assert_eq!(info.flow.report().unwrap().resources_sufficient, plan.is_some());
            assert_eq!(info.flow.offer_checkbox(), None);
        }
        assert!(matches!(ready(&LINE.replace("2233 1 ", "2233 0 ")), Err(INVALID)));
    }
    #[test]
    fn host_conflicts_prevent_either_profile() {
        for line in [LINE.to_owned(), LINE.replace("2048 1500", "961 600")] {
            for port in [18443, 7881] {
                let info = checked(Target { port, ..target() }, &line.replace("2233", &port.to_string())).unwrap();
                assert!(!info.flow.report().unwrap().ports_free);
                assert_eq!(info.flow.phase(), Phase::Blocked);
                assert_eq!(info.plan(), None);
            }
            let user = Target { user: "alex".into(), ..target() };
            let info = checked(user, &line.replace("0 root", "1000 alex")).unwrap();
            assert_eq!(info.flow.phase(), Phase::Blocked);
            assert_eq!(info.plan(), None);
        }
    }
    #[test]
    fn exact_report_or_block() {
        let good = ready(LINE).unwrap();
        assert_eq!(good.flow.phase(), Phase::Review);
        assert_eq!(good.plan(), Some(PlanProfile::Standard));
        assert_eq!(good.flow.offer_checkbox(), None);
        for (old, new) in [
            ("6505", "2000"),
            ("24.04", "19.04"),
            ("ready", "absent"),
            ("ready", "stopped"),
            ("ready", "unverified"),
            ("ready", "compose_missing"),
            ("0 0 ready", "1 0 ready"),
            ("0 0 ready", "0 1 ready"),
        ] {
            for line in [LINE.to_owned(), LINE.replace("2048 1500", "961 600")] {
                let result = ready(&line.replace(old, new)).unwrap();
                assert_eq!(result.flow.phase(), Phase::Blocked);
                assert_eq!(result.plan(), None);
            }
        }
        for bad in [
            format!("{LINE}\n{LINE}"),
            LINE.replace("root", "other"),
            LINE.replace("2233", "22"),
            LINE.replace("2048", "10"),
            LINE.replace("ready", ""),
            LINE.replace("0 0 ready", "0 3 ready"),
            LINE.replace("ready", "secret-example"),
        ] {
            assert!(matches!(ready(&bad), Err(INVALID)));
        }
    }
    #[test]
    #[ignore = "Place the libtest next to a staged archive, not in an installation"]
    fn edition27_archive_read_only() {
        let kind = std::env::var("VK_PACKAGE_FIXTURE").unwrap();
        assert!(matches!(kind.as_str(), "owner" | "client" | "damaged"));
        assert_eq!(has_server_package(), kind != "client");
        assert_eq!(archive().is_ok(), kind == "owner");
    }
    #[test]
    fn inspect_checks_stopped_containers_and_orphan_volumes() {
        // Pin the guest command surface without starting SSH or Docker in libtest.
        let commands: Vec<_> = INSPECT
            .lines()
            .filter_map(|line| line.split_once("docker -H unix:///var/run/docker.sock "))
            .map(|(_, command)| command.split(" 2>").next().unwrap().trim_end_matches(" >/dev/null"))
            .collect();
        assert_eq!(commands, ["ps -a --format '{{.Names}}'", "volume ls -q", "compose version"]);
        for marker in [
            "/opt/vorkiri-lite-lab",
            "/opt/vklite27-peers",
            "vorkiri|sivryn|^vk1-",
            "(vklite27|vkrecover28)[_-]",
            "mark_existing \"$names\" \"$pattern\"",
            "mark_existing \"$volumes\" \"$pattern\"",
        ] {
            assert!(INSPECT.contains(marker), "missing inspection guard: {marker}");
        }
    }
    #[test]
    fn synthetic_report_cannot_install() {
        let t = target();
        let mut flow = Provision::new(t);
        let id = flow.begin_check([7; 32]).unwrap();
        flow.verify_host(&id, [7; 32]).unwrap();
        let report = report(flow, &id, b"VK1 ubuntu 24.04 x86_64 0 root 2233 1 961 600 6500 0 0 ready").unwrap();
        assert!(report.plan().is_some());
        assert!(!report.installable());
    }
    #[test]
    fn server32_named_password_login_is_inspection_only() {
        let t = Target { user: "ubuntu".into(), method: Method::Password, ..target() };
        let ip = "192.0.2.31".parse().unwrap();
        let file = PinnedFile::create().unwrap();
        let cmd = pinned_command(&t, ip, &file).expect("provider login");
        assert!(cmd.as_std().get_args().any(|a| a == "ubuntu"));
        assert!(session_command(&t, ip, &file, RUNNER).is_err());
        let facts = LINE.replace("0 root", "1000 ubuntu");
        let info = checked(t, &facts).unwrap();
        assert!(info.plan().is_none() && !info.installable());
    }
    #[test]
    fn public_key_shape_and_strict_child() {
        let mut blob = b"\0\0\0\x0bssh-ed25519\0\0\0\x20".to_vec();
        blob.extend([7; 32]);
        let row = format!("vorkiri-vps ssh-ed25519 {}\r\n", STANDARD.encode(&blob));
        assert_eq!(key_blob(row.as_bytes()).unwrap(), blob);
        assert!(key_blob(row.repeat(2).as_bytes()).is_err());
        assert!(ed25519_host_digest(&blob).is_some());
        assert!(ed25519_host_digest(&blob[1..]).is_none());
        let file = PinnedFile::new(&blob).unwrap();
        let path = file.path.clone();
        let mut t = target();
        let ip = "192.0.2.10".parse().unwrap();
        let first = public_only(ip, t.port, &t.user, &file).unwrap();
        let opts: Vec<_> = first.as_std().get_args().map(|x| x.to_string_lossy().to_string()).collect();
        for opt in [
            "SessionType=none",
            "PubkeyAuthentication=no",
            "IdentityFile=none",
            "PreferredAuthentications=none",
            "PasswordAuthentication=no",
        ] {
            assert!(opts.iter().any(|a| a == opt));
        }
        assert_eq!(opts.last().unwrap(), &ip.to_string());
        let cmd = pinned_command(&t, ip, &file).unwrap();
        let args: Vec<_> = cmd.as_std().get_args().map(|x| x.to_string_lossy().to_string()).collect();
        for opt in [
            "StrictHostKeyChecking=yes",
            "BatchMode=yes",
            "PasswordAuthentication=no",
            "HostKeyAlias=vorkiri-vps",
            "PreferredAuthentications=publickey",
            "IdentityAgent=none",
            "ClearAllForwardings=yes",
        ] {
            assert!(args.iter().any(|a| a == opt));
        }
        assert!(args.ends_with(&[ip.to_string(), "sh -se".to_string()]));
        t.user = "-bad".into();
        assert!(pinned_command(&t, ip, &file).is_err());
        t.user = "root".into();
        t.method = Method::Password;
        let password = pinned_command(&t, ip, &file).unwrap();
        let flags: Vec<_> = password.as_std().get_args().map(|x| x.to_string_lossy()).collect();
        for flag in [
            "StrictHostKeyChecking=yes",
            "NumberOfPasswordPrompts=1",
            "PreferredAuthentications=password",
            "PubkeyAuthentication=no",
            "IdentityFile=none",
            "IdentityAgent=none",
        ] {
            assert!(flags.iter().any(|v| v == flag));
        }
        drop(file);
        assert!(!path.exists());
    }
}
