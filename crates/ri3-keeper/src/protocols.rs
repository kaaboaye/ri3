//! What the keeper knows about protocols: the globals it lets through, and which requests matter for putting a
//! client's objects back.
//!
//! Most of it follows from the protocol descriptions: a request with a new object creates it, a destructor ends
//! it, and of any other request the last one counts (a title, a size, a mode). [`keep`] lists the exceptions.

use wayland_client::Proxy;
use wayland_client::backend::protocol::Interface;
use wayland_client::protocol::*;
use wayland_protocols::ext::{
    data_control::v1::client::ext_data_control_manager_v1, foreign_toplevel_list::v1::client::ext_foreign_toplevel_list_v1,
    idle_notify::v1::client::ext_idle_notifier_v1, image_capture_source::v1::client as capture_source,
    image_copy_capture::v1::client::ext_image_copy_capture_manager_v1,
    session_lock::v1::client::ext_session_lock_manager_v1, workspace::v1::client::ext_workspace_manager_v1,
};
use wayland_protocols::wp::{
    alpha_modifier::v1::client::wp_alpha_modifier_v1, commit_timing::v1::client::wp_commit_timing_manager_v1,
    content_type::v1::client::wp_content_type_manager_v1, cursor_shape::v1::client::wp_cursor_shape_manager_v1,
    fifo::v1::client::wp_fifo_manager_v1, fractional_scale::v1::client::wp_fractional_scale_manager_v1,
    idle_inhibit::zv1::client::zwp_idle_inhibit_manager_v1,
    keyboard_shortcuts_inhibit::zv1::client::zwp_keyboard_shortcuts_inhibit_manager_v1,
    linux_dmabuf::zv1::client::zwp_linux_dmabuf_v1, linux_drm_syncobj::v1::client::wp_linux_drm_syncobj_manager_v1,
    pointer_constraints::zv1::client::zwp_pointer_constraints_v1, pointer_gestures::zv1::client::zwp_pointer_gestures_v1,
    pointer_warp::v1::client::wp_pointer_warp_v1,
    presentation_time::client::wp_presentation, primary_selection::zv1::client::zwp_primary_selection_device_manager_v1,
    security_context::v1::client::wp_security_context_manager_v1,
    relative_pointer::zv1::client::zwp_relative_pointer_manager_v1,
    single_pixel_buffer::v1::client::wp_single_pixel_buffer_manager_v1, tablet::zv2::client::zwp_tablet_manager_v2,
    tearing_control::v1::client::wp_tearing_control_manager_v1, text_input::zv3::client::zwp_text_input_manager_v3,
    viewporter::client::wp_viewporter,
};
use wayland_protocols::xdg::{
    activation::v1::client::xdg_activation_v1, decoration::zv1::client::zxdg_decoration_manager_v1,
    dialog::v1::client::xdg_wm_dialog_v1, foreign::zv2::client as foreign, shell::client::xdg_wm_base,
    system_bell::v1::client::xdg_system_bell_v1, toplevel_drag::v1::client::xdg_toplevel_drag_manager_v1,
    toplevel_icon::v1::client::xdg_toplevel_icon_manager_v1, xdg_output::zv1::client::zxdg_output_manager_v1,
};

mod xdg_session_management {
    #![allow(dead_code, non_camel_case_types, unused_unsafe, unused_variables)]
    #![allow(non_upper_case_globals, non_snake_case, unused_imports)]
    #![allow(missing_docs, clippy::all)]

    use wayland_client;
    use wayland_client::protocol::*;
    use wayland_protocols::xdg::shell::client::*;

    pub mod __interfaces {
        use wayland_client::backend as wayland_backend;
        use wayland_client::protocol::__interfaces::*;
        use wayland_protocols::xdg::shell::client::__interfaces::*;
        wayland_scanner::generate_interfaces!("../../protocols/xdg-session-management-v1.xml");
    }
    use self::__interfaces::*;

    wayland_scanner::generate_client_code!("../../protocols/xdg-session-management-v1.xml");
}

use xdg_session_management::xdg_session_manager_v1;
use wayland_protocols::xwayland::{
    keyboard_grab::zv1::client::zwp_xwayland_keyboard_grab_manager_v1, shell::v1::client::xwayland_shell_v1,
};
use wayland_protocols_misc::{
    server_decoration::client::org_kde_kwin_server_decoration_manager, zwp_input_method_v2::client::zwp_input_method_manager_v2,
    zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_manager_v1,
};
use wayland_protocols_wlr::{
    data_control::v1::client::zwlr_data_control_manager_v1,
    foreign_toplevel::v1::client::zwlr_foreign_toplevel_manager_v1, gamma_control::v1::client::zwlr_gamma_control_manager_v1,
    layer_shell::v1::client::zwlr_layer_shell_v1, output_management::v1::client::zwlr_output_manager_v1,
    output_power_management::v1::client::zwlr_output_power_manager_v1,
    screencopy::v1::client::zwlr_screencopy_manager_v1, virtual_pointer::v1::client::zwlr_virtual_pointer_manager_v1,
};

/// The globals clients see. Others are hidden: the keeper has to understand every message.
fn globals() -> &'static [&'static Interface] {
    static GLOBALS: std::sync::LazyLock<Vec<&'static Interface>> = std::sync::LazyLock::new(|| {
        vec![
            wl_compositor::WlCompositor::interface(),
            wl_subcompositor::WlSubcompositor::interface(),
            wl_shm::WlShm::interface(),
            wl_seat::WlSeat::interface(),
            wl_output::WlOutput::interface(),
            wl_data_device_manager::WlDataDeviceManager::interface(),
            ext_data_control_manager_v1::ExtDataControlManagerV1::interface(),
            ext_foreign_toplevel_list_v1::ExtForeignToplevelListV1::interface(),
            ext_idle_notifier_v1::ExtIdleNotifierV1::interface(),
            capture_source::ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1::interface(),
            capture_source::ext_foreign_toplevel_image_capture_source_manager_v1::ExtForeignToplevelImageCaptureSourceManagerV1::interface(),
            ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1::interface(),
            ext_session_lock_manager_v1::ExtSessionLockManagerV1::interface(),
            ext_workspace_manager_v1::ExtWorkspaceManagerV1::interface(),
            wp_alpha_modifier_v1::WpAlphaModifierV1::interface(),
            wp_commit_timing_manager_v1::WpCommitTimingManagerV1::interface(),
            wp_content_type_manager_v1::WpContentTypeManagerV1::interface(),
            wp_cursor_shape_manager_v1::WpCursorShapeManagerV1::interface(),
            wp_fifo_manager_v1::WpFifoManagerV1::interface(),
            wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1::interface(),
            zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1::interface(),
            zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1::interface(),
            zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1::interface(),
            wp_linux_drm_syncobj_manager_v1::WpLinuxDrmSyncobjManagerV1::interface(),
            zwp_pointer_constraints_v1::ZwpPointerConstraintsV1::interface(),
            zwp_pointer_gestures_v1::ZwpPointerGesturesV1::interface(),
            wp_pointer_warp_v1::WpPointerWarpV1::interface(),
            wl_fixes::WlFixes::interface(),
            wp_presentation::WpPresentation::interface(),
            zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1::interface(),
            wp_security_context_manager_v1::WpSecurityContextManagerV1::interface(),
            zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1::interface(),
            wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1::interface(),
            zwp_tablet_manager_v2::ZwpTabletManagerV2::interface(),
            wp_tearing_control_manager_v1::WpTearingControlManagerV1::interface(),
            zwp_text_input_manager_v3::ZwpTextInputManagerV3::interface(),
            wp_viewporter::WpViewporter::interface(),
            xdg_activation_v1::XdgActivationV1::interface(),
            zxdg_decoration_manager_v1::ZxdgDecorationManagerV1::interface(),
            xdg_wm_dialog_v1::XdgWmDialogV1::interface(),
            foreign::zxdg_exporter_v2::ZxdgExporterV2::interface(),
            foreign::zxdg_importer_v2::ZxdgImporterV2::interface(),
            xdg_wm_base::XdgWmBase::interface(),
            xwayland_shell_v1::XwaylandShellV1::interface(),
            zwp_xwayland_keyboard_grab_manager_v1::ZwpXwaylandKeyboardGrabManagerV1::interface(),
            xdg_system_bell_v1::XdgSystemBellV1::interface(),
            xdg_session_manager_v1::XdgSessionManagerV1::interface(),
            xdg_toplevel_drag_manager_v1::XdgToplevelDragManagerV1::interface(),
            xdg_toplevel_icon_manager_v1::XdgToplevelIconManagerV1::interface(),
            zxdg_output_manager_v1::ZxdgOutputManagerV1::interface(),
            org_kde_kwin_server_decoration_manager::OrgKdeKwinServerDecorationManager::interface(),
            zwp_input_method_manager_v2::ZwpInputMethodManagerV2::interface(),
            zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1::interface(),
            zwlr_data_control_manager_v1::ZwlrDataControlManagerV1::interface(),
            zwlr_foreign_toplevel_manager_v1::ZwlrForeignToplevelManagerV1::interface(),
            zwlr_gamma_control_manager_v1::ZwlrGammaControlManagerV1::interface(),
            zwlr_layer_shell_v1::ZwlrLayerShellV1::interface(),
            zwlr_output_manager_v1::ZwlrOutputManagerV1::interface(),
            zwlr_output_power_manager_v1::ZwlrOutputPowerManagerV1::interface(),
            zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1::interface(),
            zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1::interface(),
        ]
    });
    &GLOBALS
}

/// The interface of a global.
pub fn global(name: &str) -> Option<&'static Interface> {
    globals().iter().copied().find(|i| i.name == name)
}

/// How to remember a request that neither creates nor destroys an object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Keep {
    /// Only the last one counts, also among the requests that share a name here (`set_x`/`unset_x`).
    Last(&'static str),
    /// All of them count, in order.
    All,
    /// Like `Last` and `All`, but the objects they mention have to be set up first.
    LastLate(&'static str),
    AllLate,
    /// A request to a manager about another object, named first: the last one for each such object counts. It is
    /// repeated late, so that it does not make that object earlier than the client did, and forgotten with the object.
    AboutLate,
    /// It was about that moment: damage, a drag, an answer to an event that will come again.
    Nothing,
}

pub fn keep(interface: &str, request: &'static str) -> Keep {
    match (interface, request) {
        // Contents and commits are followed separately, damage is everything after a restart.
        ("wl_surface", "attach" | "commit" | "damage" | "damage_buffer" | "offset") => Keep::Nothing,
        ("wl_region", _) | ("wl_data_source" | "zwp_primary_selection_source_v1", "offer") => Keep::All,
        ("ext_data_control_source_v1" | "zwlr_data_control_source_v1", "offer") => Keep::All,
        ("zwp_linux_buffer_params_v1", "add") => Keep::All,
        ("xdg_toplevel_icon_v1", "add_buffer") => Keep::All,
        // Each window has its own icon. Repeating the last one early made its window before the others, so ri3 found
        // the windows of an app (Chromium) in another order after a restart.
        ("xdg_toplevel_icon_manager_v1", "set_icon") => Keep::AboutLate,
        // Written into the request that created the pool.
        ("wl_shm_pool", "resize") | ("zwp_linux_buffer_params_v1", "create") => Keep::Nothing,
        // Go with the contents they are for.
        ("wp_linux_drm_syncobj_surface_v1", "set_acquire_point" | "set_release_point") => Keep::Nothing,
        ("wl_subsurface", "place_above" | "place_below") => Keep::AllLate,
        ("wl_subsurface", "set_sync" | "set_desync") => Keep::Last("sync"),
        // Belong to the event they answer.
        ("wl_pointer", "set_cursor") | ("wp_cursor_shape_device_v1", "set_shape") | ("zwp_tablet_tool_v2", "set_cursor") => Keep::Nothing,
        ("wl_data_device", "start_drag") | ("wl_data_offer" | "zwp_primary_selection_offer_v1", _) => Keep::Nothing,
        ("xdg_toplevel_drag_v1", _) | ("xdg_session_v1" | "xdg_toplevel_session_v1", _) => Keep::Nothing,
        // Keeping the pipe in `receive` would hide from the client that it has read everything.
        ("ext_data_control_offer_v1" | "zwlr_data_control_offer_v1", _) => Keep::Nothing,
        ("wl_data_device" | "zwp_primary_selection_device_v1", "set_selection") => Keep::Nothing,
        ("xdg_wm_base", "pong") => Keep::Nothing,
        ("xdg_surface" | "zwlr_layer_surface_v1" | "ext_session_lock_surface_v1", "ack_configure") => Keep::Nothing,
        // Only allowed once the surface is a window.
        ("xdg_surface", "set_window_geometry") => Keep::LastLate("set_window_geometry"),
        ("xdg_toplevel", "show_window_menu" | "move" | "resize" | "set_minimized") => Keep::Nothing,
        ("xdg_toplevel", "set_maximized" | "unset_maximized") => Keep::Last("maximized"),
        ("xdg_toplevel", "set_fullscreen" | "unset_fullscreen") => Keep::Last("fullscreen"),
        ("xdg_toplevel", "set_parent") => Keep::LastLate("set_parent"),
        ("zxdg_toplevel_decoration_v1", "set_mode" | "unset_mode") => Keep::Last("mode"),
        ("zwlr_layer_surface_v1", "get_popup") => Keep::Nothing,
        ("xdg_activation_v1", "activate") | ("xdg_activation_token_v1", "commit") => Keep::Nothing,
        ("xdg_system_bell_v1", _) | ("wp_fifo_v1", _) | ("wp_commit_timer_v1", _) => Keep::Nothing,
        // Without its keymap the keyboard's next key is an error that ends the client.
        ("zwp_virtual_keyboard_v1", "keymap") => Keep::Last("keymap"),
        // Text input starts over when the surface gets the focus again.
        ("zwp_text_input_v3" | "zwp_input_method_v2" | "zwp_virtual_keyboard_v1", _) => Keep::Nothing,
        ("zwlr_virtual_pointer_v1", _) | ("wp_pointer_warp_v1", "warp_pointer") => Keep::Nothing,
        // Ends the registry it names, see `Connection::change`.
        ("wl_fixes", "destroy_registry") => Keep::Nothing,
        ("zwlr_screencopy_frame_v1" | "ext_image_copy_capture_frame_v1", _) => Keep::Nothing,
        ("zwlr_output_configuration_v1", "apply" | "test") => Keep::Nothing,
        ("zwlr_foreign_toplevel_handle_v1", _) => Keep::Nothing,
        ("ext_workspace_manager_v1", "commit" | "stop") => Keep::Nothing,
        // Only the keeper knows it, see `Connection::create`.
        ("wp_security_context_v1", _) => Keep::Nothing,
        ("ext_workspace_handle_v1" | "ext_workspace_group_handle_v1", _) => Keep::Nothing,
        _ => Keep::Last(request),
    }
}

/// Objects that do not outlive a restart, and the event that tells the client so. Clients cope with all of them
/// at any time: a popup is dismissed, a capture fails, a window in a list closes.
pub fn farewell(interface: &str) -> Option<&'static str> {
    Some(match interface {
        "xdg_popup" => "popup_done",
        "zwlr_screencopy_frame_v1" | "ext_image_copy_capture_frame_v1" => "failed",
        "ext_image_copy_capture_session_v1" => "stopped",
        "zwlr_foreign_toplevel_handle_v1" | "ext_foreign_toplevel_handle_v1" => "closed",
        "ext_workspace_handle_v1" | "ext_workspace_group_handle_v1" => "removed",
        "zwlr_output_head_v1" | "zwlr_output_mode_v1" => "finished",
        "zwlr_output_configuration_v1" => "cancelled",
        "wp_presentation_feedback" => "discarded",
        "zwp_tablet_v2" | "zwp_tablet_tool_v2" | "zwp_tablet_pad_v2" => "removed",
        "xdg_session_v1" => "replaced",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use wayland_client::backend::protocol::ArgumentType;

    use super::*;

    /// Every message name used in this file exists, so typos do not go unnoticed.
    #[test]
    fn farewells_are_events() {
        fn find(interface: &'static Interface, name: &str, seen: &mut Vec<&'static str>) -> Option<&'static Interface> {
            if interface.name == name {
                return Some(interface);
            }
            if seen.contains(&interface.name) {
                return None;
            }
            seen.push(interface.name);
            let messages = interface.requests.iter().chain(interface.events);
            messages.filter_map(|m| m.child_interface).find_map(|child| find(child, name, seen))
        }
        let managers = [
            "xdg_wm_base",
            "zwlr_screencopy_manager_v1",
            "ext_image_copy_capture_manager_v1",
            "zwlr_foreign_toplevel_manager_v1",
            "ext_foreign_toplevel_list_v1",
            "zwlr_output_manager_v1",
            "wp_presentation",
            "ext_workspace_manager_v1",
            "zwp_tablet_manager_v2",
            "xdg_session_manager_v1",
        ];
        for name in [
            "xdg_popup",
            "zwlr_screencopy_frame_v1",
            "ext_image_copy_capture_frame_v1",
            "ext_image_copy_capture_session_v1",
            "zwlr_foreign_toplevel_handle_v1",
            "ext_foreign_toplevel_handle_v1",
            "zwlr_output_head_v1",
            "zwlr_output_mode_v1",
            "zwlr_output_configuration_v1",
            "wp_presentation_feedback",
            "ext_workspace_handle_v1",
            "ext_workspace_group_handle_v1",
            "zwp_tablet_v2",
            "zwp_tablet_tool_v2",
            "zwp_tablet_pad_v2",
            "xdg_session_v1",
        ] {
            let interface = managers.iter().find_map(|m| find(global(m).unwrap(), name, &mut Vec::new()));
            let interface = interface.unwrap_or_else(|| panic!("no interface {name}"));
            let event = farewell(name).unwrap();
            assert!(interface.events.iter().any(|e| e.name == event), "{name} has no event {event}");
        }
    }

    /// A descriptor the keeper holds on to stays open, so whoever reads the other end never sees it close.
    #[test]
    fn requests_with_descriptors_are_not_kept() {
        fn visit(interface: &'static Interface, seen: &mut Vec<&'static str>, kept: &mut Vec<(&'static str, &'static str)>) {
            if seen.contains(&interface.name) {
                return;
            }
            seen.push(interface.name);
            for request in interface.requests {
                let creates = request.signature.iter().any(|t| matches!(t, ArgumentType::NewId));
                let has_fd = request.signature.iter().any(|t| matches!(t, ArgumentType::Fd));
                if has_fd && !creates && !matches!(keep(interface.name, request.name), Keep::Nothing) {
                    kept.push((interface.name, request.name));
                }
            }
            for message in interface.requests.iter().chain(interface.events) {
                if let Some(child) = message.child_interface {
                    visit(child, seen, kept);
                }
            }
        }
        let (mut seen, mut kept) = (Vec::new(), Vec::new());
        for interface in globals() {
            visit(interface, &mut seen, &mut kept);
        }
        assert!(seen.contains(&"ext_data_control_offer_v1") && seen.contains(&"wl_data_offer"));
        kept.sort();
        // Memory, which nobody waits for: a buffer's planes, color tables and keymaps.
        let memory = [
            ("zwlr_gamma_control_v1", "set_gamma"),
            ("zwp_linux_buffer_params_v1", "add"),
            ("zwp_virtual_keyboard_v1", "keymap"),
        ];
        assert_eq!(kept, memory);
    }

    #[test]
    fn unknown_globals_are_hidden() {
        assert!(global("wl_compositor").is_some());
        assert!(global("wl_drm").is_none());
    }
}
