pub(crate) use apartment::Apartment;
pub(crate) mod apartment;
pub use apartment::{CoTestCancel, OleBuildVersion};

pub(crate) mod activation;
pub use activation::{CoCreateInstance, CoGetInstanceFromFile, CoGetInstanceFromIStorage};

pub(crate) mod context;
pub(crate) use context::ObjectContext;
pub(crate) mod identifiers;
mod interface;
pub(crate) mod stream;
pub(crate) use stream::GlobalStream;
pub(crate) mod task_allocator;
pub use identifiers::{
    CoCreateGuid, CoFileTimeNow, CoGetCurrentProcess, IsEqualGUID, ProgIDFromCLSID, StringFromGUID2,
};
