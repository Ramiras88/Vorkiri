//! In-memory model of a new server installation. No transport or credential handling.

use std::sync::Arc;

/// SHA-256 digest of the public host key, not its display string.
pub type Fingerprint = [u8; 32];

/// Hash the OpenSSH wire-format public key, not its printable representation.
pub fn ed25519_host_digest(blob: &[u8]) -> Option<Fingerprint> {
    use sha2::{Digest, Sha256};
    let prefix = b"\0\0\0\x0bssh-ed25519\0\0\0\x20";
    if blob.strip_prefix(prefix)?.len() != 32 {
        return None;
    }
    Some(Sha256::digest(blob).into())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Password,
    Key,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Target {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub method: Method,
}

impl Target {
    pub fn valid(&self) -> bool {
        let host_ok = self.host.parse::<std::net::IpAddr>().is_ok()
            || (self.host.len() <= 253
                && self.host.bytes().any(|b| b.is_ascii_alphabetic())
                && self.host.split('.').all(|label| {
                    (1..=63).contains(&label.len())
                        && !label.starts_with('-')
                        && !label.ends_with('-')
                        && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                }));
        host_ok
            && self.port != 0
            && !self.user.is_empty()
            && !self.user.starts_with('-')
            && self.user.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    }
}

/// Compare allocation identity, not digest values. A queued event keeps its
/// own identity alive, even across a reset or reopening the wizard.
#[derive(Clone)]
pub struct AttemptId(Arc<Fingerprint>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    OfferUnavailable,
    InvalidTarget,
    StaleAttempt,
    WrongPhase,
    HostMismatch,
    LoginUnverified,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Draft,
    VerifyingHost,
    Checking,
    Blocked,
    Review,
    Installing,
    Installed,
    InstalledUnverified,
    Cancelled,
    Ready(RootLogin),
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Root,
    VerifiedSudo,
    Denied,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Port {
    Tcp(u16),
    Udp(u16),
}

/// Read-only observations. Unknown checks must not be reported as passing.
/// `actual` describes the authenticated session, not the requested login.
pub struct Preflight {
    pub actual: Target,
    pub access: Access,
    /// False for adoption, invitation, recovery or upgrade, even on an empty host.
    pub new_install: bool,
    pub instance_absent: bool,
    pub os_supported: bool,
    pub resources_sufficient: bool,
    pub docker_ready: bool,
    pub docker_bootstrap: bool,
    pub directory_free: bool,
    pub services_compatible: bool,
    pub ports_free: bool,
    pub publish: Vec<Port>,
}

impl Preflight {
    fn allows_install(&self, requested: &Target) -> bool {
        let mut occupied = std::collections::BTreeSet::from([Port::Tcp(requested.port)]);
        self.actual == *requested
            && match self.access {
                Access::Root => self.actual.user == "root",
                Access::VerifiedSudo => self.actual.user != "root",
                Access::Denied => false,
            }
            && self.new_install
            && self.instance_absent
            && self.os_supported
            && self.resources_sufficient
            && (self.docker_ready ^ self.docker_bootstrap)
            && self.directory_free
            && self.services_compatible
            && self.ports_free
            && !self.publish.is_empty()
            && self.publish.iter().all(|&port| !matches!(port, Port::Tcp(0) | Port::Udp(0)) && occupied.insert(port))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RootLogin {
    NotOffered,
    Offered,
    Deferred,
    AwaitingOwner,
    Unverified,
    OwnerConfirmed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    Cancelled,
    Failed,
}

pub struct Provision {
    target: Target,
    attempt: Option<AttemptId>,
    phase: Phase,
    report: Option<Preflight>,
    offer: Option<bool>,
}

impl Provision {
    pub fn new(target: Target) -> Self {
        Self { target, attempt: None, phase: Phase::Draft, report: None, offer: None }
    }

    pub fn target(&self) -> &Target {
        &self.target
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// Invalidate the whole snapshot on any edit, including an incomplete draft.
    pub fn reset(&mut self, target: Target) {
        *self = Self::new(target);
    }

    /// Supply the pin for this host and port from an independent trusted source.
    pub fn begin_check(&mut self, trusted: Fingerprint) -> Result<AttemptId, Error> {
        if self.phase != Phase::Draft {
            return Err(Error::WrongPhase);
        }
        if !self.target.valid() {
            return Err(Error::InvalidTarget);
        }
        let id = AttemptId(Arc::new(trusted));
        self.attempt = Some(id.clone());
        self.phase = Phase::VerifyingHost;
        Ok(id)
    }

    fn require(&self, id: &AttemptId, phase: Phase) -> Result<(), Error> {
        if !self.attempt.as_ref().is_some_and(|active| Arc::ptr_eq(&active.0, &id.0)) {
            return Err(Error::StaleAttempt);
        }
        if self.phase != phase {
            return Err(Error::WrongPhase);
        }
        Ok(())
    }

    pub fn verify_host(&mut self, id: &AttemptId, observed: Fingerprint) -> Result<(), Error> {
        self.require(id, Phase::VerifyingHost)?;
        if *id.0 != observed {
            self.phase = Phase::Failed;
            return Err(Error::HostMismatch);
        }
        self.phase = Phase::Checking;
        Ok(())
    }

    pub fn report(&self) -> Option<&Preflight> {
        self.report.as_ref()
    }

    pub fn record_preflight(&mut self, id: &AttemptId, report: Preflight) -> Result<(), Error> {
        self.require(id, Phase::Checking)?;
        self.phase = if report.allows_install(&self.target) {
            if report.access == Access::Root && report.actual.method == Method::Password {
                self.offer = Some(true);
            }
            Phase::Review
        } else {
            Phase::Blocked
        };
        self.report = Some(report);
        Ok(())
    }

    /// None means hidden. A check authorizes only an offer, never a change.
    pub fn offer_checkbox(&self) -> Option<bool> {
        self.offer.filter(|_| self.phase == Phase::Review)
    }

    pub fn set_offer(&mut self, id: &AttemptId, checked: bool) -> Result<(), Error> {
        self.require(id, Phase::Review)?;
        *self.offer.as_mut().ok_or(Error::OfferUnavailable)? = checked;
        Ok(())
    }

    pub fn confirm_install(&mut self, id: &AttemptId) -> Result<(), Error> {
        self.confirm_plan(id, false)
    }
    pub fn confirm_plan(&mut self, id: &AttemptId, allow_packages: bool) -> Result<(), Error> {
        self.require(id, Phase::Review)?;
        if self.report.as_ref().map(|r| r.docker_bootstrap) != Some(allow_packages) {
            return Err(Error::WrongPhase);
        }
        self.phase = Phase::Installing;
        Ok(())
    }

    /// Completion under the reviewed identity; not proof of owner access.
    pub fn installed(&mut self, id: &AttemptId) -> Result<(), Error> {
        self.require(id, Phase::Installing)?;
        self.phase = Phase::Installed;
        Ok(())
    }

    /// The owner has signed in to Vorkiri, not to the VPS.
    pub fn owner_signed_in(&mut self, id: &AttemptId) -> Result<(), Error> {
        self.require(id, Phase::Installed)?;
        let login = if self.offer.take() == Some(true) { RootLogin::Offered } else { RootLogin::NotOffered };
        self.phase = Phase::Ready(login);
        Ok(())
    }

    pub fn defer(&mut self, id: &AttemptId) -> Result<(), Error> {
        self.require(id, Phase::Ready(RootLogin::Offered))?;
        self.phase = Phase::Ready(RootLogin::Deferred);
        Ok(())
    }

    /// Records intent only. The owner handles any change outside the client.
    pub fn choose_manual_change(&mut self, id: &AttemptId) -> Result<(), Error> {
        self.require(id, Phase::Ready(RootLogin::Offered))?;
        self.phase = Phase::Ready(RootLogin::AwaitingOwner);
        Ok(())
    }

    /// Only an explicit owner acknowledgement of an independent login with
    /// the new password counts. This is not a machine-verified password change.
    pub fn owner_confirm_fresh_login(
        &mut self,
        id: &AttemptId,
        actual: &Target,
        observed: Fingerprint,
        independent: bool,
    ) -> Result<(), Error> {
        self.require(id, Phase::Ready(RootLogin::AwaitingOwner))?;
        if observed != *id.0 {
            self.phase = Phase::Ready(RootLogin::Unverified);
            return Err(Error::HostMismatch);
        }
        if !independent || actual != &self.target {
            return Err(Error::LoginUnverified);
        }
        self.phase = Phase::Ready(RootLogin::OwnerConfirmed);
        Ok(())
    }

    /// Capture `expected` when starting the operation, not on completion.
    /// A late failure cannot undo an already completed step.
    pub fn stop(&mut self, id: &AttemptId, expected: Phase, reason: Stop) -> Result<(), Error> {
        self.require(id, expected)?;
        self.phase = match expected {
            Phase::VerifyingHost | Phase::Checking | Phase::Review | Phase::Installing => match reason {
                Stop::Cancelled => Phase::Cancelled,
                Stop::Failed => Phase::Failed,
            },
            Phase::Installed => Phase::InstalledUnverified,
            Phase::Ready(RootLogin::Offered) => Phase::Ready(RootLogin::Deferred),
            Phase::Ready(RootLogin::AwaitingOwner) => Phase::Ready(RootLogin::Unverified),
            _ => return Err(Error::WrongPhase),
        };
        self.offer = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PIN: Fingerprint = [1; 32];

    fn root() -> Target {
        Target { host: "vps.example".into(), port: 2222, user: "root".into(), method: Method::Password }
    }

    fn clear() -> Preflight {
        Preflight {
            actual: root(),
            access: Access::Root,
            new_install: true,
            instance_absent: true,
            os_supported: true,
            resources_sufficient: true,
            docker_ready: true,
            docker_bootstrap: false,
            directory_free: true,
            services_compatible: true,
            ports_free: true,
            publish: vec![Port::Tcp(443), Port::Udp(5000)],
        }
    }

    fn checked(target: Target, report: Preflight) -> (Provision, AttemptId) {
        let mut setup = Provision::new(target);
        let id = setup.begin_check(PIN).unwrap();
        setup.verify_host(&id, PIN).unwrap();
        setup.record_preflight(&id, report).unwrap();
        (setup, id)
    }

    fn offered() -> (Provision, AttemptId) {
        let (mut setup, id) = checked(root(), clear());
        setup.confirm_install(&id).unwrap();
        setup.installed(&id).unwrap();
        setup.owner_signed_in(&id).unwrap();
        (setup, id)
    }

    #[test]
    fn changed_host_key_ends_manual_check_but_preserves_server_readiness() {
        let (mut setup, id) = offered();
        setup.choose_manual_change(&id).unwrap();
        assert_eq!(setup.owner_confirm_fresh_login(&id, &root(), [2; 32], true), Err(Error::HostMismatch));
        assert_eq!(setup.phase(), Phase::Ready(RootLogin::Unverified));
        assert_eq!(setup.owner_confirm_fresh_login(&id, &root(), PIN, true), Err(Error::WrongPhase));
    }

    #[test]
    fn interruption_blocks_late_success_without_undoing_an_install() {
        for reason in [Stop::Cancelled, Stop::Failed] {
            let (mut setup, id) = checked(root(), clear());
            setup.confirm_install(&id).unwrap();
            assert_eq!(setup.stop(&id, Phase::Checking, reason), Err(Error::WrongPhase));
            setup.stop(&id, Phase::Installing, reason).unwrap();
            assert_eq!(setup.phase(), if reason == Stop::Failed { Phase::Failed } else { Phase::Cancelled });
            assert_eq!(setup.installed(&id), Err(Error::WrongPhase));
            assert!(setup.offer_checkbox().is_none());

            let (mut setup, id) = checked(root(), clear());
            setup.confirm_install(&id).unwrap();
            setup.installed(&id).unwrap();
            setup.stop(&id, Phase::Installed, reason).unwrap();
            assert_eq!(setup.phase(), Phase::InstalledUnverified);
            assert!(setup.owner_signed_in(&id).is_err());

            let (mut setup, id) = offered();
            setup.choose_manual_change(&id).unwrap();
            setup.stop(&id, Phase::Ready(RootLogin::AwaitingOwner), reason).unwrap();
            assert_eq!(setup.phase(), Phase::Ready(RootLogin::Unverified));
            assert!(setup.owner_confirm_fresh_login(&id, &root(), PIN, true).is_err());
            assert!(setup.confirm_install(&id).is_err());
        }
    }

    #[test]
    fn owner_must_attest_to_independent_password_login_on_the_same_host() {
        let (mut setup, id) = offered();
        assert_eq!(setup.owner_confirm_fresh_login(&id, &root(), PIN, true), Err(Error::WrongPhase));
        setup.choose_manual_change(&id).unwrap();
        assert_eq!(setup.choose_manual_change(&id), Err(Error::WrongPhase));
        let (_, other) = offered();
        assert_eq!(setup.owner_confirm_fresh_login(&other, &root(), PIN, true), Err(Error::StaleAttempt));
        for (target, pin, independent) in [
            (Target { host: "other.example".into(), ..root() }, PIN, true),
            (Target { port: 22, ..root() }, PIN, true),
            (Target { user: "ops".into(), ..root() }, PIN, true),
            (Target { method: Method::Key, ..root() }, PIN, true),
            (root(), PIN, false),
        ] {
            assert!(setup.owner_confirm_fresh_login(&id, &target, pin, independent).is_err());
            assert_eq!(setup.phase(), Phase::Ready(RootLogin::AwaitingOwner));
        }
        setup.owner_confirm_fresh_login(&id, &root(), PIN, true).unwrap();
        assert_eq!(setup.phase(), Phase::Ready(RootLogin::OwnerConfirmed));
        assert_eq!(setup.owner_confirm_fresh_login(&id, &root(), PIN, true), Err(Error::WrongPhase));
    }

    #[test]
    fn later_keeps_server_ready_without_repeating_the_offer() {
        let (mut setup, id) = offered();
        setup.defer(&id).unwrap();
        assert_eq!(setup.phase(), Phase::Ready(RootLogin::Deferred));
        assert!(setup.owner_signed_in(&id).is_err());
        assert!(setup.choose_manual_change(&id).is_err());
        assert!(setup.begin_check(PIN).is_err());
    }

    #[test]
    fn docker_bootstrap_requires_separate_matching_consent() {
        let mut f = Provision::new(root());
        let id = f.begin_check([5; 32]).unwrap();
        f.verify_host(&id, [5; 32]).unwrap();
        f.record_preflight(&id, Preflight { docker_ready: false, docker_bootstrap: true, ..clear() }).unwrap();
        assert_eq!(f.confirm_install(&id), Err(Error::WrongPhase));
        assert_eq!(f.phase(), Phase::Review);
        f.confirm_plan(&id, true).unwrap();
        assert_eq!(f.phase(), Phase::Installing);
    }
    #[test]
    fn root_offer_is_optional_and_waits_for_owner_access_to_vorkiri() {
        let (mut setup, id) = checked(root(), clear());
        assert_eq!(setup.offer_checkbox(), Some(true));
        setup.set_offer(&id, false).unwrap();
        assert_eq!(setup.offer_checkbox(), Some(false));
        assert_eq!(setup.installed(&id), Err(Error::WrongPhase));
        setup.confirm_install(&id).unwrap();
        assert_eq!(setup.set_offer(&id, true), Err(Error::WrongPhase));
        assert_eq!(setup.owner_signed_in(&id), Err(Error::WrongPhase));
        setup.installed(&id).unwrap();
        assert_eq!(setup.phase(), Phase::Installed);
        setup.owner_signed_in(&id).unwrap();
        assert_eq!(setup.phase(), Phase::Ready(RootLogin::NotOffered));
        assert_eq!(setup.owner_signed_in(&id), Err(Error::WrongPhase));
    }

    #[test]
    fn key_and_sudo_install_but_cannot_opt_in() {
        for (target, access) in [
            (Target { method: Method::Key, ..root() }, Access::Root),
            (Target { user: "ops".into(), ..root() }, Access::VerifiedSudo),
        ] {
            let report = Preflight { actual: target.clone(), access, ..clear() };
            let (mut setup, id) = checked(target, report);
            assert_eq!(setup.offer_checkbox(), None);
            assert!(setup.set_offer(&id, true).is_err());
            setup.confirm_install(&id).unwrap();
            setup.installed(&id).unwrap();
            setup.owner_signed_in(&id).unwrap();
            assert_eq!(setup.phase(), Phase::Ready(RootLogin::NotOffered));
        }
    }

    #[test]
    fn old_consent_and_install_events_cannot_cross_attempts() {
        let (mut setup, old) = checked(root(), clear());
        setup.set_offer(&old, false).unwrap();
        setup.confirm_install(&old).unwrap();
        setup.reset(root());
        let id = setup.begin_check(PIN).unwrap();
        setup.verify_host(&id, PIN).unwrap();
        assert_eq!(setup.record_preflight(&old, clear()), Err(Error::StaleAttempt));
        setup.record_preflight(&id, clear()).unwrap();
        assert_eq!(setup.set_offer(&old, false), Err(Error::StaleAttempt));
        assert_eq!(setup.offer_checkbox(), Some(true));
        assert_eq!(setup.confirm_install(&old), Err(Error::StaleAttempt));
        setup.confirm_install(&id).unwrap();
        assert_eq!(setup.installed(&old), Err(Error::StaleAttempt));
        setup.installed(&id).unwrap();
        assert_eq!(setup.owner_signed_in(&old), Err(Error::StaleAttempt));
        setup.owner_signed_in(&id).unwrap();
        assert_eq!(setup.phase(), Phase::Ready(RootLogin::Offered));
    }

    #[test]
    fn preflight_needs_host_trust_and_review_needs_explicit_confirmation() {
        let mut setup = Provision::new(root());
        let id = setup.begin_check(PIN).unwrap();
        assert_eq!(setup.record_preflight(&id, clear()), Err(Error::WrongPhase));
        setup.verify_host(&id, PIN).unwrap();
        assert_eq!(setup.confirm_install(&id), Err(Error::WrongPhase));
        setup.record_preflight(&id, clear()).unwrap();
        assert_eq!(setup.phase(), Phase::Review);
        assert_eq!(setup.report().unwrap().publish, clear().publish);
        assert_eq!(setup.record_preflight(&id, clear()), Err(Error::WrongPhase));
        setup.confirm_install(&id).unwrap();
        assert_eq!(setup.phase(), Phase::Installing);
        assert_eq!(setup.confirm_install(&id), Err(Error::WrongPhase));
    }

    #[test]
    fn any_conflict_blocks_confirmation_and_remains_visible() {
        for report in [
            Preflight { access: Access::Denied, ..clear() },
            Preflight { new_install: false, ..clear() },
            Preflight { instance_absent: false, ..clear() },
            Preflight { os_supported: false, ..clear() },
            Preflight { resources_sufficient: false, ..clear() },
            Preflight { docker_ready: false, ..clear() },
            Preflight { directory_free: false, ..clear() },
            Preflight { services_compatible: false, ..clear() },
            Preflight { ports_free: false, ..clear() },
            Preflight { publish: vec![Port::Tcp(0)], ..clear() },
            Preflight { publish: vec![Port::Tcp(root().port)], ..clear() },
            Preflight { publish: vec![Port::Udp(5000), Port::Udp(5000)], ..clear() },
            Preflight { actual: Target { method: Method::Key, ..root() }, ..clear() },
            Preflight { actual: Target { user: "admin".into(), ..root() }, ..clear() },
        ] {
            let (mut setup, id) = checked(root(), report);
            assert_eq!(setup.phase(), Phase::Blocked);
            assert!(setup.report().is_some());
            assert_eq!(setup.offer_checkbox(), None);
            assert_eq!(setup.confirm_install(&id), Err(Error::WrongPhase));
            setup.reset(root());
            assert!(setup.report().is_none());
        }
    }

    #[test]
    fn invalid_targets_never_start_and_mismatches_stop_the_attempt() {
        let mut setup = Provision::new(root());
        for draft in [
            Target { host: String::new(), ..root() },
            Target { host: "vps.example:22".into(), ..root() },
            Target { host: "user@vps.example".into(), ..root() },
            Target { port: 0, ..root() },
            Target { user: "-opt".into(), ..root() },
            Target { user: "root\n".into(), ..root() },
        ] {
            setup.reset(draft);
            assert!(setup.begin_check(PIN).is_err());
            assert_eq!(setup.phase(), Phase::Draft);
        }
        for host in ["192.0.2.1", "2001:db8::1", "vps.example"] {
            setup.reset(Target { host: host.into(), ..root() });
            let id = setup.begin_check(PIN).unwrap();
            assert!(setup.begin_check(PIN).is_err());
            assert_eq!(setup.verify_host(&id, [2; 32]), Err(Error::HostMismatch));
            assert_eq!(setup.verify_host(&id, PIN), Err(Error::WrongPhase));
            assert_eq!(setup.phase(), Phase::Failed);
        }
    }

    #[test]
    fn edits_and_retries_invalidate_even_identical_attempts() {
        let mut setup = Provision::new(root());
        for changed in [
            Target { host: "other.example".into(), ..root() },
            Target { port: 22, ..root() },
            Target { user: "admin".into(), ..root() },
            Target { method: Method::Key, ..root() },
            root(),
        ] {
            let old = setup.begin_check(PIN).unwrap();
            setup.reset(changed.clone());
            assert!(setup.target() == &changed);
            assert_eq!(setup.phase(), Phase::Draft);
            let current = setup.begin_check(PIN).unwrap();
            assert_eq!(setup.verify_host(&old, PIN), Err(Error::StaleAttempt));
            assert_eq!(setup.phase(), Phase::VerifyingHost);
            setup.verify_host(&current, PIN).unwrap();
            assert_eq!(setup.phase(), Phase::Checking);
            setup.reset(root());
        }
    }
}
