//! Process route and the independent, editable next-start profile.
use crate::network_disk::{self, Profile};
use sivryn_client_core::pilot::{self, ProbeError};
use std::{
    net::{IpAddr, SocketAddr},
    sync::OnceLock,
};

#[derive(Clone, PartialEq, Eq)]
pub enum Active {
    Direct,
    Proxy(Profile),
    Blocked,
}
static ACTIVE: OnceLock<Active> = OnceLock::new();

fn details(p: &Profile) -> Option<(String, String)> {
    if p.user.is_empty() && p.password.is_empty() { None } else { Some((p.user.clone(), p.password.clone())) }
}
fn address(p: &Profile) -> Option<String> {
    if !p.port.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let ip = p.ip.parse::<IpAddr>().ok()?;
    Some(SocketAddr::new(ip, p.port.parse().ok()?).to_string())
}
#[cfg(test)]
pub(crate) fn fixture_server() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/test_profiles.py");
        let output = std::process::Command::new("python")
            .args(["-IB", "-X", "utf8"])
            .arg(script)
            .arg("--public-fixture")
            .output()
            .expect("test fixture needs Python with cryptography");
        assert!(output.status.success(), "test fixture needs Python with cryptography");
        let (pin, data) = output.stdout.split_at(64);
        sivryn_client_core::server_profile::activate_bytes(String::from_utf8(pin.to_vec()).unwrap(), data).unwrap();
    });
}
fn valid(p: &Profile) -> bool {
    if !p.proxy {
        return *p == Profile::default();
    }
    address(p).is_some_and(|s| pilot::validate_socks5(&s, details(p)))
}
fn load() -> Result<Option<Profile>, ()> {
    let saved = network_disk::load()?;
    if saved.as_ref().is_some_and(|p| !valid(p)) {
        return Err(());
    }
    Ok(saved)
}
/// Called exactly once, before restoring an account or constructing a client.
pub fn initialize() {
    ACTIVE.get_or_init(|| match load() {
        Ok(Some(p)) if p.proxy => {
            if pilot::set_socks5(&address(&p).expect("validated"), details(&p)).is_ok() {
                Active::Proxy(p)
            } else {
                Active::Blocked
            }
        }
        Ok(_) => {
            pilot::pin_route(true).expect("route before clients");
            Active::Direct
        }
        Err(_) => {
            pilot::pin_route(false).expect("route before clients");
            Active::Blocked
        }
    });
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Check {
    Idle,
    Running,
    Passed,
    Failed(ProbeError),
    WriteError,
    Api(bool),
}
#[derive(Clone)]
pub struct Editor {
    pub active: Active,
    saved_profile: Option<Profile>,
    pub draft: Profile,
    pub auth: bool,
    pub open: bool,
    pub check: Check,
    generation: u64,
}
impl Editor {
    pub fn from_disk() -> Self {
        #[cfg(test)]
        if ACTIVE.get().is_none() {
            return Self::new(Ok(None), Active::Direct);
        }
        let active = ACTIVE.get().expect("route before UI").clone();
        let saved = load();
        Self::new(saved, active)
    }
    pub fn new(saved: Result<Option<Profile>, ()>, active: Active) -> Self {
        let first = !matches!(saved, Ok(Some(_)));
        let mut me = Self {
            active,
            saved_profile: saved.ok().flatten(),
            draft: Profile::default(),
            auth: false,
            open: false,
            check: Check::Idle,
            generation: 0,
        };
        if first {
            me.begin();
        }
        me
    }
    pub fn pending(&self) -> bool {
        self.saved_profile.as_ref().is_some_and(|p| match &self.active {
            Active::Direct => p.proxy,
            Active::Proxy(q) => p != q,
            Active::Blocked => true,
        })
    }
    pub fn next_is_proxy(&self) -> bool {
        self.saved_profile.as_ref().is_some_and(|p| p.proxy)
    }
    pub fn enter(&mut self) {
        if self.saved_profile.is_none() {
            self.begin()
        }
    }
    pub fn begin(&mut self) {
        self.changed();
        self.open = true;
        self.draft = self.saved_profile.clone().unwrap_or_default();
        self.auth = !self.draft.user.is_empty();
        self.draft.password = String::new();
        if !self.draft.proxy {
            self.draft.proxy =
                matches!(self.active, Active::Blocked | Active::Proxy(_)) && self.saved_profile.is_none();
            self.draft.port = "1080".into();
        }
    }
    pub fn changed(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.check = Check::Idle;
    }
    pub fn cancel(&mut self) {
        self.changed();
        self.open = false;
        self.draft = Profile::default();
        self.auth = false;
    }
    pub fn select(&mut self, proxy: bool) {
        self.changed();
        self.draft.proxy = proxy;
    }
    pub fn reusable(&self) -> bool {
        self.auth
            && self.saved_profile.as_ref().is_some_and(|p| {
                p.proxy
                    && !p.password.is_empty()
                    && p.ip == self.draft.ip
                    && p.port == self.draft.port
                    && p.user == self.draft.user
            })
    }
    pub fn candidate(&self) -> Result<Profile, ProbeError> {
        if !self.draft.proxy {
            return Ok(Profile::default());
        }
        let mut p = self.draft.clone();
        if !self.auth {
            p.user.clear();
            p.password.clear();
        } else {
            if p.password.is_empty() && self.reusable() {
                p.password = self.saved_profile.as_ref().unwrap().password.clone();
            }
            if p.user.is_empty() || p.password.is_empty() {
                return Err(ProbeError::Invalid);
            }
        }
        p.ip = p.ip.trim().to_owned();
        p.port = p.port.trim().to_owned();
        if valid(&p) { Ok(p) } else { Err(ProbeError::Invalid) }
    }
    pub fn can_save(&self) -> bool {
        self.open && (!self.draft.proxy || self.check == Check::Passed) && self.candidate().is_ok()
    }
    pub fn start_probe(&mut self) -> Result<(u64, Profile), ProbeError> {
        self.changed();
        let candidate = if self.open {
            self.candidate()
        } else if let Active::Proxy(p) = &self.active {
            Ok(p.clone())
        } else {
            Err(ProbeError::Invalid)
        };
        match candidate {
            Ok(p) if p.proxy => {
                self.check = Check::Running;
                Ok((self.generation, p))
            }
            _ => {
                self.check = Check::Failed(ProbeError::Invalid);
                Err(ProbeError::Invalid)
            }
        }
    }
    pub fn start_api(&mut self) -> Option<u64> {
        if self.open || self.pending() || !matches!(self.active, Active::Direct) {
            return None;
        }
        self.changed();
        self.check = Check::Running;
        Some(self.generation)
    }
    pub fn finish_api(&mut self, ticket: u64, ok: bool) {
        if self.generation == ticket && self.check == Check::Running {
            self.check = Check::Api(ok)
        }
    }
    pub fn finish(&mut self, ticket: u64, result: Result<(), ProbeError>) {
        if self.generation == ticket && self.check == Check::Running {
            self.check = match result {
                Ok(()) => Check::Passed,
                Err(e) => Check::Failed(e),
            }
        }
    }
    fn saved(&mut self, p: Profile) {
        self.saved_profile = Some(p);
        self.cancel();
    }
    pub fn save(&mut self) {
        if !self.can_save() {
            return;
        }
        if let Ok(p) = self.candidate() {
            if network_disk::save(&p).is_ok() {
                self.saved(p);
            } else {
                self.check = Check::WriteError;
            }
        }
    }
}
pub async fn probe(profile: Profile) -> Result<(), ProbeError> {
    let addr = address(&profile).ok_or(ProbeError::Invalid)?;
    pilot::probe_socks5(&addr, details(&profile)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    fn example() -> Profile {
        Profile {
            proxy: true,
            ip: "127.0.0.1".into(),
            port: "1080".into(),
            user: "sample".into(),
            password: "not-a-real-secret".into(),
        }
    }
    #[cfg(windows)]
    #[test]
    fn network18d_process_restart() {
        use std::{env, fs, process::Command};
        let root = std::env::temp_dir();
        assert!(root.is_absolute());
        if let Ok(mode) = env::var("VK18D_CASE") {
            sivryn_client_core::server_profile::activate().unwrap();
            let dir = crate::settings::config_dir().unwrap();
            assert!(dir.starts_with(&root) && dir.ends_with(crate::settings::storage_name()));
            initialize();
            let mut editor = Editor::from_disk();
            match mode.as_str() {
                "initial" => {
                    assert!(pilot::direct_enabled() && editor.open);
                    network_disk::save(&example()).unwrap();
                    assert!(pilot::direct_enabled());
                }
                "proxy" => {
                    assert!(!pilot::direct_enabled() && !editor.open && !editor.pending());
                    assert!(matches!(editor.active,Active::Proxy(ref p) if *p==example()));
                    editor.begin();
                    editor.select(false);
                    editor.save();
                    assert!(editor.pending() && !pilot::direct_enabled());
                }
                "direct" => assert!(pilot::direct_enabled() && !editor.open && !editor.pending()),
                "blocked" => {
                    assert!(!pilot::direct_enabled() && editor.open && matches!(editor.active, Active::Blocked))
                }
                _ => panic!(),
            }
            return;
        }
        let tmp = root.join(format!("network18d-process-{}", std::process::id()));
        fs::create_dir(&tmp).unwrap();
        let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/test_profiles.py");
        let out =
            Command::new("python").args(["-IB", "-X", "utf8"]).arg(script).arg("--public-fixture").output().unwrap();
        assert!(out.status.success());
        let (pin, data) = out.stdout.split_at(64);
        let pin = std::str::from_utf8(pin).unwrap();
        let profiles = tmp.join("VorkiriServers");
        fs::create_dir(&profiles).unwrap();
        fs::write(profiles.join(format!("{pin}.json")), data).unwrap();
        for mode in ["initial", "proxy", "direct", "blocked"] {
            if mode == "blocked" {
                // Damage only the disposable profile; a read error must not select direct.
                let folder = tmp.join(format!("Vorkiri25-{pin}-LabNet18d"));
                for item in fs::read_dir(folder).unwrap() {
                    let path = item.unwrap().path();
                    if path.is_file() {
                        fs::write(path, b"damaged").unwrap();
                    }
                }
            }
            let output = Command::new(env::current_exe().unwrap())
                .args(["--exact", "network::tests::network18d_process_restart", "--test-threads=1"])
                .env("APPDATA", &tmp)
                .env("VORKIRI_PROFILE", "LabNet18d")
                .env("VK18D_CASE", mode)
                .env("VORKIRI_SERVER", pin)
                .output()
                .unwrap();
            assert!(
                output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
                "failed phase {mode}"
            );
        }
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn network18d_first_visit_edit_cancel_and_restart() {
        fixture_server();
        let mut form = Editor::new(Ok(None), Active::Direct);
        assert!(form.open);
        form.select(true);
        form.draft = example();
        form.auth = true;
        let (ticket, _) = form.start_probe().unwrap_or_else(|_| panic!());
        form.changed();
        form.finish(ticket, Ok(()));
        assert!(!form.can_save());
        let (ticket, _) = form.start_probe().unwrap_or_else(|_| panic!());
        form.finish(ticket, Ok(()));
        assert!(form.can_save());
        let saved = form.candidate().unwrap_or_else(|_| panic!());
        form.saved(saved.clone());
        assert!(form.pending() && !form.open && form.active == Active::Direct);
        let mut after = Editor::new(Ok(Some(saved.clone())), Active::Proxy(saved));
        assert!(!after.open && !after.pending());
        after.begin();
        assert!(after.draft.password.is_empty());
        assert!(after.candidate().is_ok());
        after.draft.port = "9999".into();
        assert!(after.candidate().is_err(), "never send a saved password to a new endpoint");
        after.cancel();
        assert!(!after.open && after.draft.password.is_empty());
        after.begin();
        after.select(false);
        assert!(after.start_probe().is_err());
        assert!(after.can_save() && after.candidate().is_ok_and(|p| p == Profile::default()));
    }
    #[test]
    fn network18d_rejects_bad_addresses_and_missing_secrets() {
        fixture_server();
        let mut form = Editor::new(Err(()), Active::Blocked);
        assert!(form.open && !form.can_save());
        form.select(true);
        form.draft = example();
        form.auth = true;
        for port in ["0", "65536", "+1", "abc", ""] {
            form.draft.port = port.into();
            assert!(form.candidate().is_err());
        }
        form.draft.port = "1080".into();
        for addr in ["localhost", "0.0.0.0", "https://127.0.0.1", ""] {
            form.draft.ip = addr.into();
            assert!(form.candidate().is_err());
        }
        form.draft.ip = "::1".into();
        assert!(form.candidate().is_ok());
        form.draft.password.clear();
        assert!(form.candidate().is_err());
        form.auth = false;
        assert!(form.candidate().is_ok_and(|p| p.user.is_empty()));
    }
}
