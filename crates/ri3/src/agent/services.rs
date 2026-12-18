//! The services of a session: its bus starts only what is listed here.
//!
//! Programs of the user's desktop that a second bus starts again would fight with the first ones over the user's files and
//! settings. So a session has:
//!
//! - the desktop portal with GTK's backend, for the native file chooser. Not the document portal (a FUSE mount for
//!   sandboxed apps) nor the permission store: the portal does without them.
//! - the accessibility bus, which toolkits ask for when they start.
//!
//! Everything else gets the answer that it does not exist, at once. Above all the keyring: a session has no access to the
//! user's passwords, and Chromium keeps the session's own profile without one. The user's settings can be read, but there
//! is no dconf to change them.

use std::ffi::OsString;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::settings;

const GTK_PORTAL: &str = "org.freedesktop.impl.portal.desktop.gtk";
const SERVICES: [&str; 3] = ["org.freedesktop.portal.Desktop", GTK_PORTAL, "org.a11y.Bus"];

/// Writes the configuration of the session's bus and portal. `state` is where the session keeps what outlives it.
pub fn prepare(dir: &Path, state: &Path) -> io::Result<()> {
    let create = |dir: PathBuf| std::fs::create_dir_all(&dir).map(|()| dir);
    let services = create(dir.join("ri3/bus.d/services"))?;
    let portals = create(portals(dir))?;
    if let Some(gtk) = find_data("xdg-desktop-portal/portals/gtk.portal")
        && find_service(GTK_PORTAL).is_some()
    {
        std::fs::copy(gtk, portals.join("gtk.portal"))?;
        for name in SERVICES {
            write_service(&services, name, state)?;
        }
    } else {
        tracing::warn!("no xdg-desktop-portal-gtk: apps of agent sessions use their own file choosers");
        write_service(&services, "org.a11y.Bus", state)?;
    }
    std::fs::write(
        portals.join("session.portal"),
        format!("[portal]\nDBusName={}\nInterfaces=org.freedesktop.impl.portal.Settings\n", settings::BUS_NAME),
    )?;
    std::fs::write(
        portals.join("portals.conf"),
        "[preferred]\ndefault=gtk\norg.freedesktop.impl.portal.Settings=session;gtk\n",
    )?;
    std::fs::write(bus_config(dir), bus_configuration(&address(dir), &services))
}

/// Where the portal finds its backends and which to use (`$XDG_DESKTOP_PORTAL_DIR`), instead of in the user's config.
pub fn portals(dir: &Path) -> PathBuf {
    dir.join("ri3/bus.d/portals")
}

pub fn bus_config(dir: &Path) -> PathBuf {
    dir.join("ri3/bus.d/session.conf")
}

/// The bus listens where programs look for it without `$DBUS_SESSION_BUS_ADDRESS`.
pub fn address(dir: &Path) -> String {
    bus_address(&dir.join("bus"))
}

pub fn bus_address(socket: &Path) -> String {
    let escape = |byte: &u8| match byte {
        b'-' | b'_' | b'/' | b'.' | b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z' => char::from(*byte).to_string(),
        byte => format!("%{byte:02x}"),
    };
    format!("unix:path={}", socket.as_os_str().as_bytes().iter().map(escape).collect::<String>())
}

/// The session's bus. Messages are at most 32 MiB (dbus-daemon's own default; its configuration for sessions allows 1 GB):
/// what apps and portals send over a session bus is small, and an app should not make another one (`ri3-agent` reading
/// the accessibility tree) take in a gigabyte.
fn bus_configuration(address: &str, services: &Path) -> String {
    let services = services.display().to_string().replace('&', "&amp;").replace('<', "&lt;");
    format!(
        r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <keep_umask/>
  <listen>{address}</listen>
  <auth>EXTERNAL</auth>
  <servicedir>{services}</servicedir>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
  <limit name="max_incoming_bytes">1000000000</limit>
  <limit name="max_outgoing_bytes">1000000000</limit>
  <limit name="max_message_size">33554432</limit>
  <limit name="max_connections_per_user">100000</limit>
  <limit name="max_names_per_connection">50000</limit>
  <limit name="max_match_rules_per_connection">50000</limit>
  <limit name="max_replies_per_connection">50000</limit>
</busconfig>
"#
    )
}

fn data_dirs() -> Vec<PathBuf> {
    let dirs = std::env::var_os("XDG_DATA_DIRS").filter(|dirs| !dirs.is_empty());
    std::env::split_paths(&dirs.unwrap_or_else(|| "/usr/local/share:/usr/share".into())).collect()
}

fn find_data(file: &str) -> Option<PathBuf> {
    data_dirs().into_iter().map(|dir| dir.join(file)).find(|path| path.is_file())
}

/// The command that starts a D-Bus service of the system.
fn find_service(name: &str) -> Option<String> {
    let text = std::fs::read_to_string(find_data(&format!("dbus-1/services/{name}.service"))?).ok()?;
    text.lines().find_map(|line| line.strip_prefix("Exec=")).map(|command| command.trim().to_string())
}

fn write_service(services: &Path, name: &str, state: &Path) -> io::Result<()> {
    let Some(command) = find_service(name) else { return Ok(()) };
    let environment = if name == GTK_PORTAL { private_data(state) } else { String::new() };
    std::fs::write(
        services.join(format!("{name}.service")),
        format!("[D-BUS Service]\nName={name}\nExec={environment}{command}\n"),
    )
}

/// Runs a service so that it finds the user's data, like icons, but writes its own elsewhere: GTK's file chooser puts
/// every file into the list of recently used ones.
fn private_data(state: &Path) -> String {
    let users = std::env::var_os("XDG_DATA_HOME").filter(|dir| !dir.is_empty()).map(PathBuf::from);
    let users = users.or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/share")));
    let dirs = std::env::join_paths(users.into_iter().chain(data_dirs())).unwrap_or_else(|_| OsString::from("/usr/share"));
    let quote = |text: &str| text.replace('\\', "\\\\").replace('"', "\\\"");
    let home = quote(&state.join("data").display().to_string());
    format!("/usr/bin/env \"XDG_DATA_HOME={home}\" \"XDG_DATA_DIRS={}\" ", quote(&dirs.to_string_lossy()))
}

/// Enables the AT-SPI accessibility bus on the agent session's private session bus (`org.a11y.Status.IsEnabled`,
/// and `ScreenReaderEnabled` on versions of `at-spi2-core` that still expose it). Only called inside an isolated
/// agent session, never on the user's bus.
pub fn enable_accessibility() {
    let Ok(address) = std::env::var("DBUS_SESSION_BUS_ADDRESS") else { return };
    if address.is_empty() {
        return;
    }
    let result: zbus::Result<()> = zbus::block_on(async {
        let conn = zbus::connection::Builder::address(address.as_str())
            .method_timeout(Duration::from_secs(3))
            .build()
            .await?;
        let props = zbus::Proxy::new(&conn, "org.a11y.Bus", "/org/a11y/bus", "org.freedesktop.DBus.Properties").await?;
        let _: () = props.call("Set", &("org.a11y.Status", "IsEnabled", zbus::Variant::from(true))).await?;
        // Removed in at-spi2-core 2.60+, still read by older Chromium/Firefox on older distros.
        let _: zbus::Result<()> =
            props.call("Set", &("org.a11y.Status", "ScreenReaderEnabled", zbus::Variant::from(true))).await;
        Ok(())
    });
    if let Err(err) = result {
        tracing::warn!(%err, "could not enable AT-SPI accessibility on the agent session bus");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bus_addresses_are_escaped() {
        assert_eq!(bus_address(Path::new("/run/user/1000/bus")), "unix:path=/run/user/1000/bus");
        assert_eq!(bus_address(Path::new("/tmp/a b,c")), "unix:path=/tmp/a%20b%2cc");
    }

    #[test]
    fn the_bus_starts_nothing_else() {
        let root = std::env::temp_dir().join(format!("ri3-services-{}", std::process::id()));
        prepare(&root, &root.join("state")).unwrap();
        for entry in std::fs::read_dir(root.join("ri3/bus.d/services")).unwrap() {
            let name = entry.unwrap().file_name().into_string().unwrap();
            assert!(SERVICES.iter().any(|service| name == format!("{service}.service")), "{name}");
        }
        assert!(std::fs::read_to_string(bus_config(&root)).unwrap().contains(&address(&root)));
        std::fs::remove_dir_all(root).unwrap();
    }
}
