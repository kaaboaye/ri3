//! Keeps apps connected while ri3 is replaced by a new version, restarts or crashes.
//!
//! On Wayland the compositor is the display server: when it ends, so do all apps. `ri3-session` stands in
//! between. It listens on the Wayland socket, starts ri3 and passes every client's messages on. When ri3 ends it
//! starts ri3 again and puts each client's objects back ([`connection`]), so apps do not notice. ri3 finds the
//! layout it had in a file the keeper holds ([`state`]). The keeper also holds the GPUs and input devices for ri3, so
//! that the monitors keep their picture.

pub mod connection;
pub mod control;
pub mod log;
pub mod object;
pub mod protocols;
pub mod relay;
pub mod state;
pub mod wire;
pub mod x11;
