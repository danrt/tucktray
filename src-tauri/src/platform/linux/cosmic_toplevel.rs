//! Client bindings for COSMIC's toplevel-info protocol, generated from the
//! vendored `protocols/cosmic-toplevel-info-unstable-v1.xml` (see the note at
//! its top for why it is vendored and what was changed).

#![allow(
    dead_code,
    missing_docs,
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    unused_imports,
    clippy::all
)]

/// The scanner types the untyped object arguments (the two deprecated
/// workspace events) as `super::wayland_client::ObjectId`, which the real
/// crate doesn't export; this stand-in adds it.
mod wayland_client {
    pub use ::wayland_client::backend::ObjectId;
    pub use ::wayland_client::*;
}
use ::wayland_client::protocol::*;
use wayland_protocols::ext::foreign_toplevel_list::v1::client::*;
use wayland_protocols::ext::workspace::v1::client::*;

pub mod __interfaces {
    use wayland_client::protocol::__interfaces::*;
    use wayland_protocols::ext::foreign_toplevel_list::v1::client::__interfaces::*;
    use wayland_protocols::ext::workspace::v1::client::__interfaces::*;
    wayland_scanner::generate_interfaces!("protocols/cosmic-toplevel-info-unstable-v1.xml");
}
use self::__interfaces::*;

wayland_scanner::generate_client_code!("protocols/cosmic-toplevel-info-unstable-v1.xml");
