//! `org.kde.StatusNotifierWatcher`: the registry tray items announce themselves to. Desktops have one; here the bar
//! provides it unless another program (or another bar) already does.

use futures_channel::mpsc::UnboundedSender;
use zbus::interface;
use zbus::message::Header;
use zbus::object_server::SignalEmitter;

use super::host::Input;

pub const NAME: &str = "org.kde.StatusNotifierWatcher";
pub const PATH: &str = "/StatusNotifierWatcher";

pub struct Watcher {
    /// Registered items as `<bus name><object path>`.
    items: Vec<String>,
    host: UnboundedSender<Input>,
}

/// The bus name and object path of a registered item. The path is left out by items that use the usual one.
pub fn split_item(item: &str) -> (&str, &str) {
    match item.find('/') {
        Some(slash) => item.split_at(slash),
        None => (item, "/StatusNotifierItem"),
    }
}

/// How an item is registered: applications send their bus name, an object path on their own connection, or both.
fn item_name(argument: &str, sender: &str) -> String {
    if argument.starts_with('/') {
        return format!("{sender}{argument}");
    }
    let (service, path) = split_item(argument);
    format!("{service}{path}")
}

impl Watcher {
    pub fn new(host: UnboundedSender<Input>) -> Watcher {
        Watcher { items: Vec::new(), host }
    }

    /// Adds an item and asks the host to report when its bus name goes away. One that registers again is
    /// announced again: it may have been set up only now.
    pub async fn add(&mut self, item: String, emitter: &SignalEmitter<'_>) {
        if !self.items.contains(&item) {
            let _ = self.host.unbounded_send(Input::Watch(split_item(&item).0.to_string()));
            self.items.push(item.clone());
        }
        let _ = Watcher::status_notifier_item_registered(emitter, &item).await;
    }

    /// Removes the items of a bus name that is gone.
    pub async fn remove(&mut self, service: &str, emitter: &SignalEmitter<'_>) {
        let (gone, kept) = std::mem::take(&mut self.items).into_iter().partition(|i| split_item(i).0 == service);
        self.items = kept;
        let gone: Vec<String> = gone;
        for item in gone {
            let _ = Watcher::status_notifier_item_unregistered(emitter, &item).await;
        }
    }
}

#[interface(name = "org.kde.StatusNotifierWatcher")]
impl Watcher {
    async fn register_status_notifier_item(
        &mut self,
        service: &str,
        #[zbus(header)] header: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) {
        let Some(sender) = header.sender() else { return };
        self.add(item_name(service, sender), &emitter).await;
    }

    /// The bar that provides the watcher is itself a host, so there is always one.
    async fn register_status_notifier_host(
        &mut self,
        _service: &str,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) {
        let _ = Watcher::status_notifier_host_registered(&emitter).await;
    }

    #[zbus(property)]
    fn registered_status_notifier_items(&self) -> Vec<String> {
        self.items.clone()
    }

    #[zbus(property)]
    fn is_status_notifier_host_registered(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn protocol_version(&self) -> i32 {
        0
    }

    #[zbus(signal)]
    async fn status_notifier_item_registered(emitter: &SignalEmitter<'_>, service: &str) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn status_notifier_item_unregistered(emitter: &SignalEmitter<'_>, service: &str) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn status_notifier_host_registered(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn status_notifier_host_unregistered(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn item_names() {
        assert_eq!(item_name("org.kde.StatusNotifierItem-12-1", ":1.5"), "org.kde.StatusNotifierItem-12-1/StatusNotifierItem");
        assert_eq!(item_name("/org/ayatana/NotificationItem/nm_applet", ":1.5"), ":1.5/org/ayatana/NotificationItem/nm_applet");
        assert_eq!(item_name(":1.7/Item", ":1.5"), ":1.7/Item");
        assert_eq!(split_item(":1.5/a/b"), (":1.5", "/a/b"));
        assert_eq!(split_item(":1.5"), (":1.5", "/StatusNotifierItem"));
    }
}
