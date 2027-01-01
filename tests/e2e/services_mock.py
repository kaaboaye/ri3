#!/usr/bin/env python3
"""Pretends to be what the bar's controls talk to beside PipeWire: NetworkManager, BlueZ and logind on the system bus, and
tailscaled on its socket. Only what the controls use, with just enough behind it to see whether they work.

    services_mock.py DIRECTORY

Calls that change something are written to DIRECTORY/calls. Lines written to the pipe DIRECTORY/do change things:
  ap SSID STRENGTH [PSK]    a network appears, with the password it has
  unplug / plug             the Ethernet cable
  stranger NAME             a Bluetooth device to pair, which asks whether its number is right
  portal on|off             the network wants a sign-in
"""
import json
import os
import socket
import sys
import threading

import dbus
import dbus.lowlevel
import dbus.mainloop.glib
from gi.repository import GLib

HERE = sys.argv[1]
NM, NM_PATH = "org.freedesktop.NetworkManager", "/org/freedesktop/NetworkManager"
BLUEZ = "org.bluez"
PROPERTIES, MANAGER = "org.freedesktop.DBus.Properties", "org.freedesktop.DBus.ObjectManager"
ETH, WIFI = f"{NM_PATH}/Devices/1", f"{NM_PATH}/Devices/2"
O = dbus.ObjectPath
NONE = O("/")

dbus.mainloop.glib.DBusGMainLoop(set_as_default=True)
bus = dbus.SystemBus()
calls = open(f"{HERE}/calls", "a", buffering=1)


def log(*words):
    print(*words, file=calls)


# path -> interface -> properties
objects = {
    NM_PATH: {NM: {
        "WirelessEnabled": True, "WirelessHardwareEnabled": True, "PrimaryConnectionType": "802-3-ethernet",
        "Connectivity": dbus.UInt32(4), "ConnectivityCheckUri": "http://check.example/",
    }},
    ETH: {
        f"{NM}.Device": {"State": dbus.UInt32(100), "Managed": True, "Ip4Config": O(f"{NM_PATH}/IP4Config/1"), "ActiveConnection": NONE},
        f"{NM}.Device.Wired": {"Speed": dbus.UInt32(1000)},
    },
    WIFI: {
        f"{NM}.Device": {"State": dbus.UInt32(30), "Managed": True, "Ip4Config": NONE, "ActiveConnection": NONE},
        f"{NM}.Device.Wireless": {"AccessPoints": dbus.Array([], signature="o"), "ActiveAccessPoint": NONE},
    },
    f"{NM_PATH}/IP4Config/1": {f"{NM}.IP4Config": {
        "AddressData": dbus.Array([dbus.Dictionary({"address": "192.168.0.2", "prefix": dbus.UInt32(24)}, signature="sv")], signature="a{sv}"),
    }},
    "/org/bluez": {"org.bluez.AgentManager1": {}},
    "/org/bluez/hci0": {"org.bluez.Adapter1": {"Powered": True, "Discovering": False}},
    "/org/bluez/hci0/dev_1": {
        "org.bluez.Device1": {"Adapter": O("/org/bluez/hci0"), "Alias": "Headphones", "Name": "Headphones", "Icon": "audio-headset",
                              "Paired": True, "Connected": False},
    },
}
# Saved networks: path -> (ssid, password)
profiles = {}
passwords = {}
agent = None
counter = 10


def number():
    global counter
    counter += 1
    return counter


def signal(path, interface, member, signature, *args):
    message = dbus.lowlevel.SignalMessage(path, interface, member)
    message.append(*args, signature=signature)
    bus.send_message(message)


def change(path, interface, **values):
    objects[path][interface].update(values)
    signal(path, PROPERTIES, "PropertiesChanged", "sa{sv}as", interface, values, [])


def root_of(path):
    return "/" if path.startswith("/org/bluez") else "/org/freedesktop"


def add(path, interfaces):
    objects[path] = interfaces
    signal(root_of(path), MANAGER, "InterfacesAdded", "oa{sa{sv}}", O(path), interfaces)


def remove(path):
    interfaces = list(objects.pop(path))
    signal(root_of(path), MANAGER, "InterfacesRemoved", "oas", O(path), interfaces)


# ----- NetworkManager -----

def ssid_of(point):
    return bytes(objects[point][f"{NM}.AccessPoint"]["Ssid"]).decode()


def add_point(ssid, strength, password=None):
    path = f"{NM_PATH}/AccessPoint/{number()}"
    passwords[ssid] = password
    add(path, {f"{NM}.AccessPoint": {
        "Ssid": dbus.ByteArray(ssid.encode()), "Strength": dbus.Byte(strength), "Flags": dbus.UInt32(1 if password else 0),
        "WpaFlags": dbus.UInt32(0), "RsnFlags": dbus.UInt32(0x100 if password else 0),
    }})
    points = objects[WIFI][f"{NM}.Device.Wireless"]["AccessPoints"]
    change(WIFI, f"{NM}.Device.Wireless", AccessPoints=dbus.Array([*points, O(path)], signature="o"))


def add_profile(ssid, password):
    path = f"{NM_PATH}/Settings/{number()}"
    profiles[path] = (ssid, password)
    add(path, {f"{NM}.Settings.Connection": {"Unsaved": False}})
    return path


def device_state(new, reason=0):
    device = objects[WIFI][f"{NM}.Device"]
    old = device["State"]
    change(WIFI, f"{NM}.Device", State=dbus.UInt32(new))
    signal(WIFI, f"{NM}.Device", "StateChanged", "uuu", dbus.UInt32(new), dbus.UInt32(old), dbus.UInt32(reason))


def activate(profile, point):
    active = f"{NM_PATH}/ActiveConnection/{number()}"
    add(active, {f"{NM}.Connection.Active": {"Connection": O(profile), "State": dbus.UInt32(1)}})
    change(WIFI, f"{NM}.Device", ActiveConnection=O(active))
    change(WIFI, f"{NM}.Device.Wireless", ActiveAccessPoint=O(point))
    device_state(50)
    right = passwords[ssid_of(point)] in (None, profiles[profile][1])

    def finish():
        if right:
            change(active, f"{NM}.Connection.Active", State=dbus.UInt32(2))
            device_state(100)
        else:
            device_state(120, 7)
            change(WIFI, f"{NM}.Device.Wireless", ActiveAccessPoint=NONE)
            device_state(30)
        return False

    GLib.timeout_add(400, finish)
    return active


def settings_of(path):
    ssid, password = profiles[path]
    settings = {"connection": {"id": ssid, "type": "802-11-wireless"}, "802-11-wireless": {"ssid": dbus.ByteArray(ssid.encode())}}
    if password:
        settings["802-11-wireless-security"] = {"key-mgmt": "wpa-psk"}
    return {name: dbus.Dictionary(section, signature="sv") for name, section in settings.items()}


# ----- BlueZ -----

def pair(path, message):
    """Asks the agent for the number, then is paired or not."""
    name, agent_path = agent

    def answered(*_):
        log("paired", path)
        change(path, "org.bluez.Device1", Paired=True)
        bus.send_message(dbus.lowlevel.MethodReturnMessage(message))

    def refused(error):
        log("refused", path)
        bus.send_message(dbus.lowlevel.ErrorMessage(message, "org.bluez.Error.AuthenticationRejected", "Authentication Rejected"))

    bus.call_async(name, agent_path, "org.bluez.Agent1", "RequestConfirmation", "ou", (O(path), dbus.UInt32(482916)), answered, refused)


# ----- calls -----

class Refused(Exception):
    pass


def handle(message, path, interface, member, args, sender):
    """Returns (signature, *values) for the reply, or None if it comes later."""
    global agent
    if (interface, member) == (MANAGER, "GetManagedObjects"):
        mine = {O(p): i for p, i in objects.items() if root_of(p) == path}
        return "a{oa{sa{sv}}}", mine
    if (interface, member) == (PROPERTIES, "Set"):
        of, name, value = args
        log("set", path, name, value)
        change(path, of, **{str(name): value})
        if name == "WirelessEnabled" and not value:
            change(path, of, PrimaryConnectionType="802-3-ethernet")
        return ("",)
    if member == "ActivateConnection":
        profile, _, point = args
        log("activate", profiles[profile][0])
        return "o", O(activate(str(profile), str(point)))
    if member == "AddAndActivateConnection":
        settings, _, point = args
        password = settings.get("802-11-wireless-security", {}).get("psk")
        log("add", ssid_of(str(point)), password, settings.get("802-11-wireless-security", {}).get("key-mgmt"))
        profile = add_profile(ssid_of(str(point)), password and str(password))
        return "oo", O(profile), O(activate(profile, str(point)))
    if member == "GetSettings":
        return "a{sa{sv}}", settings_of(path)
    if member == "Update":
        password = str(args[0]["802-11-wireless-security"]["psk"])
        log("update", profiles[path][0], password)
        profiles[path] = (profiles[path][0], password)
        return ("",)
    if member == "Delete":
        log("delete", profiles[path][0])
        del profiles[path]
        remove(path)
        return ("",)
    if (interface, member) == (f"{NM}.Device", "Disconnect"):
        log("disconnect")
        change(WIFI, f"{NM}.Device.Wireless", ActiveAccessPoint=NONE)
        device_state(30)
        return ("",)
    if interface == "org.bluez.Device1" and member in ("Connect", "Disconnect"):
        log(member.lower(), path)
        change(path, interface, Connected=member == "Connect")
        if member == "Connect":
            objects[path].setdefault("org.bluez.Battery1", {})
            change(path, "org.bluez.Battery1", Percentage=dbus.Byte(80))
        return ("",)
    if (interface, member) == ("org.bluez.Device1", "Pair"):
        return pair(path, message)
    if member in ("StartDiscovery", "StopDiscovery"):
        log(member)
        change(path, interface, Discovering=member == "StartDiscovery")
        return ("",)
    if member == "RegisterAgent":
        agent = (sender, str(args[0]))
        return ("",)
    if interface.startswith("org.freedesktop.login1"):
        log("logind", member)
        if member == "Lock":
            signal(path, interface, "Lock", "")
        return ("",)
    if member in ("RequestScan", "RequestDefaultAgent", "UnregisterAgent"):
        return ("",)
    raise Refused(f"{interface}.{member}")


def received(_, message):
    if message.get_type() != dbus.lowlevel.MESSAGE_TYPE_METHOD_CALL or message.get_interface() == "org.freedesktop.DBus.Peer":
        return dbus.lowlevel.HANDLER_RESULT_NOT_YET_HANDLED
    try:
        args = message.get_args_list(byte_arrays=True)
        answer = handle(message, message.get_path(), message.get_interface(), message.get_member(), args, message.get_sender())
        if answer is not None:
            reply = dbus.lowlevel.MethodReturnMessage(message)
            reply.append(*answer[1:], signature=answer[0])
            bus.send_message(reply)
    except Exception as error:  # noqa: BLE001: everything goes back to the caller
        log("error", repr(error))
        bus.send_message(dbus.lowlevel.ErrorMessage(message, "org.freedesktop.DBus.Error.Failed", str(error)))
    return dbus.lowlevel.HANDLER_RESULT_HANDLED


# ----- tailscaled -----

class Tailscaled:
    def __init__(self):
        self.state, self.operator, self.watchers = "Running", "", []
        self.server = socket.socket(socket.AF_UNIX)
        self.server.bind(f"{HERE}/tailscaled.sock")
        self.server.listen()
        threading.Thread(target=self.run, daemon=True).start()

    def run(self):
        while True:
            client, _ = self.server.accept()
            request = client.recv(4096).decode().splitlines()
            path = request[0].split()[1]
            if path.startswith("/set/"):  # from the pretended `tailscale` program
                what, value = path.removeprefix("/set/").split("=")
                setattr(self, what, value)
                log("tailscale", what, value)
                for watcher in self.watchers:
                    try:
                        watcher.sendall(b'{"State":6}\n')
                    except OSError:
                        pass
                client.sendall(b"HTTP/1.0 200 OK\r\n\r\n{}")
            elif "watch-ipn-bus" in path:
                client.sendall(b'HTTP/1.0 200 OK\r\n\r\n{"State":6}\n')
                self.watchers.append(client)
                continue
            else:
                body = {"BackendState": self.state} if "status" in path else {"OperatorUser": self.operator}
                client.sendall(b"HTTP/1.0 200 OK\r\n\r\n" + json.dumps(body).encode())
            client.close()


# ----- the test's wishes -----

def wish(line):
    word, *rest = line.split()
    if word == "ap":
        add_point(rest[0], int(rest[1]), rest[2] if len(rest) > 2 else None)
    elif word in ("plug", "unplug"):
        change(ETH, f"{NM}.Device", State=dbus.UInt32(100 if word == "plug" else 20))
        change(NM_PATH, NM, PrimaryConnectionType="802-3-ethernet" if word == "plug" else "")
    elif word == "stranger":
        add(f"/org/bluez/hci0/dev_{number()}", {"org.bluez.Device1": {
            "Adapter": O("/org/bluez/hci0"), "Alias": rest[0], "Name": rest[0], "Icon": "input-gaming", "Paired": False,
            "Connected": False, "RSSI": dbus.Int16(-50)}})
    elif word == "portal":
        change(NM_PATH, NM, Connectivity=dbus.UInt32(2 if rest[0] == "on" else 4))
    return False


def wishes():
    os.mkfifo(f"{HERE}/do")
    while True:
        with open(f"{HERE}/do") as pipe:
            for line in pipe:
                GLib.idle_add(wish, line)


Tailscaled()
add_point("Home", 85, "homehome")
add_point("Cafe", 60)
add_point("Neighbour", 35, "secretsecret")
add_profile("Home", "homehome")
bus.add_message_filter(received)
threading.Thread(target=wishes, daemon=True).start()
for name in (NM, BLUEZ, "org.freedesktop.login1"):
    bus.request_name(name)
GLib.MainLoop().run()
