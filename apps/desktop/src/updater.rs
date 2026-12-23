//! Inno setup manages this build. No Velopack hooks or lab update channel.
pub fn is_installed() -> bool {
    false
}
pub fn current_version() -> &'static str {
    env!("VORKIRI_VERSION")
}
