# ri3 development image: toolchain, compositor build deps and test clients.
# Build and run it through ./dev at the repository root.
# clang: libclang for bindgen, which generates the PipeWire bindings at build time.
FROM archlinux:latest

RUN pacman -Syu --noconfirm --needed \
        base-devel git rust mold pkgconf clang \
        wayland wayland-protocols libxkbcommon libxkbcommon-x11 libinput seatd \
        systemd-libs libdrm mesa libglvnd pixman \
        libx11 libxcursor libxrandr libxi libxcb xcb-util-wm \
        xorg-xwayland xorg-server-xvfb \
        cairo pango fontconfig ttf-dejavu \
        dbus pipewire wireplumber xdg-desktop-portal xdg-desktop-portal-gtk \
        foot weston xterm gtk3 gtk3-demos chromium i3status \
        jq python wayland-utils wlr-randr \
        swaylock swayidle grim slurp wl-clipboard wtype rofi python-dbusmock \
        gstreamer gst-plugins-base gst-plugins-good gst-plugin-pipewire \
        network-manager-applet \
    && pacman -Scc --noconfirm

# For tests/perf/latency.sh: the real i3 to compare with, and a terminal many i3 setups start. In a step of their own,
# from the archive in case the mirrors have moved on, so that nothing above changes with them.
RUN echo 'Server = https://archive.archlinux.org/packages/.all' >>/etc/pacman.d/mirrorlist \
    && pacman -S --noconfirm --needed i3-wm xfce4-terminal && pacman -Scc --noconfirm

# For tests/e2e/fcitx.sh: a real input method, with an engine whose result is easy to predict.
RUN pacman -S --noconfirm --needed fcitx5 fcitx5-hangul && pacman -Scc --noconfirm

# A real client of the GlobalShortcuts portal.
RUN pacman -S --noconfirm --needed electron && pacman -Scc --noconfirm

# Real clients of the smaller protocols and of X11's EWMH: night light, workspaces in another bar, remote control, Vulkan
# on the CPU (Mesa's WSI asks for fifo and commit-timing), wmctrl and xdotool, and a pretended touchpad in the VM.
RUN pacman -S --noconfirm --needed wlsunset waybar wayvnc vulkan-tools vulkan-swrast wmctrl xdotool xorg-xprop \
        python-libevdev && pacman -Scc --noconfirm

# For tests/visual: contact sheets and videos of recorded frames.
RUN pacman -S --noconfirm --needed ffmpeg python-pillow && pacman -Scc --noconfirm

# For tests/perf: perf counts and profiles (RI3_PERF=1 ./dev), heaptrack finds where allocations come from.
RUN pacman -S --noconfirm --needed perf heaptrack && pacman -Scc --noconfirm

# A Wayland GTK 4 client for restart and output tests.
RUN pacman -S --noconfirm --needed gtk4 && pacman -Scc --noconfirm

# The XSETTINGS manager many i3 setups start for their X11 apps: ri3 has to leave it its selection, also across restarts
# (tests/e2e/restart.sh).
RUN pacman -S --noconfirm --needed xsettingsd && pacman -Scc --noconfirm

# ri3 runs on the developer's Manjaro, whose libdisplay-info is older than Arch's: ri3 is linked with that one (.so.3),
# while weston keeps the .so.4 it came with. Change it when `./update` says that a library is missing on the host.
RUN curl -fsSo /tmp/ldi.tar.zst \
        https://archive.archlinux.org/packages/l/libdisplay-info/libdisplay-info-0.3.0-1-x86_64.pkg.tar.zst \
    && tar -C / -xf /tmp/ldi.tar.zst usr/include usr/lib && rm /tmp/ldi.tar.zst

ARG UID=1000
ARG GID=1000
RUN groupadd -g ${GID} dev && useradd -m -u ${UID} -g ${GID} dev \
    && mkdir -p /home/dev/.cargo/registry /home/dev/.cargo/git /run/user/${UID} \
    && chown -R dev:dev /home/dev/.cargo /run/user/${UID} && chmod 700 /run/user/${UID}

USER dev
ENV CARGO_HOME=/home/dev/.cargo \
    XDG_RUNTIME_DIR=/run/user/1000 \
    RUSTFLAGS="-C link-arg=-fuse-ld=mold"
WORKDIR /src
