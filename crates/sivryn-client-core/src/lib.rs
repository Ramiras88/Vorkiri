//! UI-independent client logic shared by every Sivryn frontend.

mod api;
mod gateway;
pub mod pilot;
pub mod provision;
mod route;
pub mod server_profile;

pub use api::{ApiClient, ClientError};
pub use gateway::{GatewayConnection, connect_gateway, install_crypto_provider};
pub use sivryn_protocol as protocol;
