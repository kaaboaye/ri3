#!/bin/sh
# Builds /vm/initramfs: busybox, the modules needed to mount the root file system over 9p, and ./init.
set -eu
version=$(basename /usr/lib/modules/*)
ln -sf "/usr/lib/modules/${version}/vmlinuz" /vm/vmlinuz

root=$(mktemp -d)
mkdir -p "${root}/bin" "${root}/modules"
cp /usr/bin/busybox "${root}/bin/"
install -m755 /vm/init "${root}/init"
# In load order, dependencies first.
for module in virtio_pci 9pnet_virtio 9p overlay; do
    modprobe -S "${version}" --show-depends "${module}"
done | awk '$1 == "insmod" && !seen[$2]++ { print $2 }' | while read -r file; do
    name=$(basename "${file}" .zst)
    zstd -qdc "${file}" >"${root}/modules/${name}"
    echo "${name}" >>"${root}/modules/order"
done
(cd "${root}" && find . | bsdtar --format newc -cf - -T - --no-recursion) >/vm/initramfs
rm -r "${root}"
