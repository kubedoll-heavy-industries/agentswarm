pub mod behaviour;
pub mod codec;
pub mod config;
pub mod discovery;
pub mod error;
pub mod swarm;

pub use config::SwarmConfig;
pub use discovery::{MessageRouter, PeerDiscovery};
pub use error::{NetError, NetResult};
pub use swarm::{NetEvent, SwarmHandle, start};
