use laravel::Enum;
use serde::{Deserialize, Serialize};

macro_rules! column_enums {
    ($($name:ident { $($variant:ident),+ $(,)? })+) => {$(
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Enum)]
        #[serde(rename_all = "snake_case")]
        pub enum $name {
            $($variant),+
        }

        impl From<$name> for protocol::$name {
            fn from(value: $name) -> Self {
                match value {
                    $($name::$variant => Self::$variant),+
                }
            }
        }

        impl From<protocol::$name> for $name {
            fn from(value: protocol::$name) -> Self {
                match value {
                    $(protocol::$name::$variant => Self::$variant),+
                }
            }
        }
    )+};
}

column_enums! {
    Provider { Claude, Codex }
    SetupStatus { Pending, Running, Ready, Failed }
    TurnStatus { Pending, Running, Completed, Interrupted, Failed }
    Role { User, Assistant }
    ToolStatus { Running, Complete }
    TaskStatus { Running, Completed, Failed, Stopped }
    SecretStatus { Pending, Saved, Declined }
    ProviderTaskKind { SignIn, Update }
    ProviderTaskStatus { Pending, Running, Waiting, Completed, Failed, Canceled }
    QuestionStatus { Open, Answered, Dismissed }
    PrState { Open, Merged, Closed }
}
