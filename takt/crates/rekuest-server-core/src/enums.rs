//! The enumerations of a declaration (`rekuest_core/enums.py`). Serialized as their names.

use serde::{Deserialize, Serialize};

macro_rules! wire_enum {
    ($(#[$meta:meta])* $name:ident { $($variant:ident),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[allow(non_camel_case_types, clippy::upper_case_acronyms)]
        pub enum $name { $($variant),+ }

        impl $name {
            /// The wire value (the Python enum's value).
            pub fn value(self) -> &'static str {
                match self { $(Self::$variant => stringify!($variant)),+ }
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.value())
            }
        }
    };
}

wire_enum!(
    /// The kind of action.
    ActionKind {
        FUNCTION,
        GENERATOR
    }
);
wire_enum!(
    /// A port's structural type: decides which of children, identifier and choices it carries.
    PortKind {
        INT,
        STRING,
        STRUCTURE,
        LIST,
        BOOL,
        DICT,
        FLOAT,
        DATE,
        UNION,
        ENUM,
        MODEL,
        MEMORY_STRUCTURE,
        INTERFACE,
        QUANTITY,
        CALLBACK,
        ASSET,
        BINDING
    }
);

impl PortKind {
    /// CALLBACK, ASSET, BINDING: only a catalog types a prop by them, never an agent's port.
    pub fn is_catalog_only(self) -> bool {
        matches!(
            self,
            PortKind::CALLBACK | PortKind::ASSET | PortKind::BINDING
        )
    }
}

wire_enum!(
    /// A blok local's kind: a port kind, or ANY (an untyped value; no action port is ever ANY).
    LocalKind {
        INT,
        STRING,
        STRUCTURE,
        LIST,
        BOOL,
        DICT,
        FLOAT,
        DATE,
        UNION,
        ENUM,
        MODEL,
        MEMORY_STRUCTURE,
        INTERFACE,
        QUANTITY,
        ANY
    }
);

impl LocalKind {
    /// The port kind it is, or none for ANY.
    pub fn port_kind(self) -> Option<PortKind> {
        match self {
            LocalKind::INT => Some(PortKind::INT),
            LocalKind::STRING => Some(PortKind::STRING),
            LocalKind::STRUCTURE => Some(PortKind::STRUCTURE),
            LocalKind::LIST => Some(PortKind::LIST),
            LocalKind::BOOL => Some(PortKind::BOOL),
            LocalKind::DICT => Some(PortKind::DICT),
            LocalKind::FLOAT => Some(PortKind::FLOAT),
            LocalKind::DATE => Some(PortKind::DATE),
            LocalKind::UNION => Some(PortKind::UNION),
            LocalKind::ENUM => Some(PortKind::ENUM),
            LocalKind::MODEL => Some(PortKind::MODEL),
            LocalKind::MEMORY_STRUCTURE => Some(PortKind::MEMORY_STRUCTURE),
            LocalKind::INTERFACE => Some(PortKind::INTERFACE),
            LocalKind::QUANTITY => Some(PortKind::QUANTITY),
            LocalKind::ANY => None,
        }
    }
}

impl From<PortKind> for LocalKind {
    fn from(kind: PortKind) -> Self {
        match kind {
            PortKind::INT => LocalKind::INT,
            PortKind::STRING => LocalKind::STRING,
            PortKind::STRUCTURE => LocalKind::STRUCTURE,
            PortKind::LIST => LocalKind::LIST,
            PortKind::BOOL => LocalKind::BOOL,
            PortKind::DICT => LocalKind::DICT,
            PortKind::FLOAT => LocalKind::FLOAT,
            PortKind::DATE => LocalKind::DATE,
            PortKind::UNION => LocalKind::UNION,
            PortKind::ENUM => LocalKind::ENUM,
            PortKind::MODEL => LocalKind::MODEL,
            PortKind::MEMORY_STRUCTURE => LocalKind::MEMORY_STRUCTURE,
            PortKind::INTERFACE => LocalKind::INTERFACE,
            PortKind::QUANTITY => LocalKind::QUANTITY,
            // Never an agent's port (refused at parse): untyped, should one get here.
            PortKind::CALLBACK | PortKind::ASSET | PortKind::BINDING => LocalKind::ANY,
        }
    }
}

wire_enum!(
    /// The kind of assign widget.
    AssignWidgetKind {
        SEARCH,
        CHOICE,
        SLIDER,
        CUSTOM,
        STRING,
        STATE_CHOICE,
        PROXY
    }
);
wire_enum!(
    /// The kind of return widget.
    ReturnWidgetKind { CHOICE, CUSTOM }
);
wire_enum!(
    /// The kind of a port effect.
    EffectKind {
        MESSAGE,
        HIDE,
        CUSTOM
    }
);
wire_enum!(
    /// What running an implementation again would do to the world: informational only.
    Effects {
        NONE,
        REPEATABLE,
        UNKNOWN,
        IRREVERSIBLE
    }
);
wire_enum!(
    /// How an implementation runs: a WORKFLOW may call other actions and is resumed.
    Execution { PLAIN, WORKFLOW }
);
wire_enum!(
    /// The kind of action scope.
    ActionScope {
        GLOBAL,
        LOCAL,
        BRIDGE_GLOBAL_TO_LOCAL,
        BRIDGE_LOCAL_TO_GLOBAL
    }
);
wire_enum!(
    /// How a requires/provides descriptor compares the object's value at `key` with `value`.
    DescriptorOperator {
        MATCHES,
        EXISTS,
        LTE,
        GTE,
        EQUALS,
        CONTAINS,
        NOT_EQUALS,
        IN,
        NOT_IN
    }
);
wire_enum!(
    /// The part of a state entry a state accessor reads.
    OptionKey {
        LABEL,
        DESCRIPTION,
        LOGO,
        VALUE
    }
);
wire_enum!(
    /// What a file an agent brings with it is.
    AssetKind {
        MODEL_3D,
        IMAGE,
        CAD,
        FRAME
    }
);
wire_enum!(
    /// When a client shows an action's own blok: for a run of the action, or before one, to start it.
    ActionBlokPhase { RUN, ASSIGN }
);
wire_enum!(
    /// What draws a blok, as its `<Blok context=...>` says, and the renderer a catalog component
    /// lives in: PANEL (panels, dashboards, popouts), SCENE (a 3D view) or LOGO (an SVG drawing:
    /// an agent's logo, or an action's when the blok's kind is action).
    ComponentContext { PANEL, SCENE, LOGO }
);
wire_enum!(
    /// Severity of a registration finding: errors abort registration, so only WARNING is stored.
    DiagnosticLevel { WARNING }
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enums_travel_as_their_names() {
        assert_eq!(
            serde_json::to_value(PortKind::MEMORY_STRUCTURE).unwrap(),
            "MEMORY_STRUCTURE"
        );
        assert_eq!(
            serde_json::from_value::<DescriptorOperator>("NOT_IN".into()).unwrap(),
            DescriptorOperator::NOT_IN
        );
        assert_eq!(Effects::IRREVERSIBLE.value(), "IRREVERSIBLE");
    }
}
