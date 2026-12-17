//! The frames, as the server reads them (`facade/messages.py`).
//!
//! The wire types are `rekuest-protocol`'s. What only a server needs is here: the declaration a
//! `REGISTER` carries, parsed as the registration will validate it.

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use rekuest_protocol::messages::*;

/// One GPU of an agent's machine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentGpu {
    pub name: String,
    #[serde(default)]
    pub memory_mib: Option<i32>,
}

/// What an agent's machine has, as a runtime formula reads it. Unknown stays null.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AgentHardware {
    #[serde(default)]
    pub cpu_count: Option<i32>,
    #[serde(default)]
    pub memory_mib: Option<i32>,
    #[serde(default)]
    pub gpus: Vec<AgentGpu>,
}

/// What a `REGISTER` declares besides the token: the agent's name and, when it declares at all,
/// its implementations, states, locks, bloks, assets, slots and extent (validated by
/// `facade::registration`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RegisterDeclaration {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub implementations: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub states: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locks: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bloks: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assets: Option<Vec<Value>>,
    /// Where things go on it, in its frame.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slots: Option<Vec<Value>>,
    /// The box it takes in a room: width, height, depth. Sent as `footprint` before the rename.
    #[serde(default, alias = "footprint", skip_serializing_if = "Option::is_none")]
    pub extent: Option<Vec<f64>>,
    /// What it could reach in theory, in its frame.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reach: Option<Value>,
    /// Whether it moves within its frame, and where its body may go there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub movable: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range: Option<Value>,
    /// What an older agent says controls its lifecycle. Accepted and never read: the
    /// supervisor is the app that provisioned the client, from the token's `act` claim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supervisor: Option<String>,
    /// What the agent's machine has. Written on every `REGISTER`, and not
    /// part of the declaration (or its hash): moving machines declares nothing new.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hardware: Option<AgentHardware>,
    /// The arkitekt-spec the agent was written against, without which it is refused. Written on
    /// every `REGISTER`, and not part of the declaration (or its hash): an upgrade that declares
    /// nothing new still says it. What the server may send an agent is what `features` says, never
    /// this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec_version: Option<String>,
}

impl RegisterDeclaration {
    /// Whether this `REGISTER` carries a declaration to reconcile.
    pub fn declares(&self) -> bool {
        self.hash.is_some()
            || self.implementations.is_some()
            || self.states.is_some()
            || self.locks.is_some()
            || self.bloks.is_some()
            || self.assets.is_some()
            || self.slots.is_some()
            || self.extent.is_some()
            || self.reach.is_some()
            || self.movable.is_some()
            || self.range.is_some()
    }
}

/// A frame from an agent, as this server parses it.
pub type AgentFrame = Envelope<RegisterDeclaration>;

#[cfg(test)]
mod tests {
    use super::RegisterDeclaration;
    use rekuest_core::inputs::ImplementAgentInputModel;
    use serde_json::json;

    /// A field this lacks is dropped without a word: the agent registers without it.
    #[test]
    fn register_keeps_what_places_it() {
        let declaration: RegisterDeclaration = serde_json::from_value(json!({
            "slots": [{"name": "insert", "affine_matrix": [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.25], [0.0, 0.0, 1.0, 0.1], [0.0, 0.0, 0.0, 1.0]]}],
            "footprint": [0.4, 0.45, 0.4],
            "reach": {"outer": 0.92},
            "movable": true,
            "range": {"extent": [4.0, 0.0, 3.0]},
        }))
        .unwrap();
        let payload: ImplementAgentInputModel =
            serde_json::from_value(serde_json::to_value(&declaration).unwrap()).unwrap();
        assert_eq!(payload.slots.map(|s| s.len()), Some(1));
        assert_eq!(payload.extent, Some(vec![0.4, 0.45, 0.4]));
        assert_eq!(payload.reach.and_then(|r| r.outer), Some(0.92));
        assert_eq!(payload.movable, Some(true));
        assert_eq!(payload.range.map(|r| r.extent), Some(vec![4.0, 0.0, 3.0]));
        // Sent under its new name too.
        let renamed: RegisterDeclaration =
            serde_json::from_value(json!({"extent": [0.5, 1.0, 0.5]})).unwrap();
        assert_eq!(renamed.extent, Some(vec![0.5, 1.0, 0.5]));
    }
}
