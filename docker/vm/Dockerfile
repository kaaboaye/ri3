# A virtual machine for testing ri3 on (virtual) hardware: QEMU, a kernel and an initramfs on top of ri3-dev. The guest
# boots this image's own file system, shared over 9p, so it has the libraries and test clients ri3 is built against.
# Built and started by tests/vm/run.sh.
FROM ri3-dev
USER root

# The versions known to ri3-dev's package database, from the archive first: a mirror that has moved on can still list a
# package but no longer have its signature, and pacman does not look for that elsewhere. Nothing the dev image already
# has is upgraded. `linux` without an initramfs generator: the guest brings its own.
RUN sed -i '1i Server = https://archive.archlinux.org/packages/.all' /etc/pacman.d/mirrorlist \
    && pacman -S --noconfirm --needed --assume-installed initramfs \
        linux busybox qemu-system-x86 qemu-ui-egl-headless \
        qemu-hw-display-virtio-gpu-gl qemu-hw-display-virtio-gpu-pci-gl \
        qemu-hw-display-virtio-gpu qemu-hw-display-virtio-gpu-pci \
        lightdm lightdm-gtk-greeter zsh xorg-xrdb numlockx \
    && pacman -Scc --noconfirm

COPY mkinitramfs.sh init /vm/
RUN /vm/mkinitramfs.sh

# The guest: no password, a login shell on the first console, and a service that runs the test driver's commands.
COPY guest/ /
RUN passwd -d dev && systemctl enable vm-agent.service \
    && systemctl mask systemd-firstboot.service systemd-networkd.service systemd-resolved.service \
        systemd-timesyncd.service systemd-homed.service systemd-userdbd.socket systemd-hwdb-update.service \
        systemd-journal-catalog-update.service systemd-update-done.service ldconfig.service \
        systemd-sysusers.service systemd-networkd.socket systemd-networkd-wait-online.service

WORKDIR /src
