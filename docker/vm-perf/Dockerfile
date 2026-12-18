# The virtual machine of tests/vm with what tests/perf/monitor.sh and tests/perf/suite.sh compare ri3 with that ri3-dev
# does not have already (Xorg, i3, xfce4-terminal and Chromium it has): picom, the compositor many i3 users run; mpv for
# the video workloads; xrandr to place two monitors next to each other on X; perf for the processor's counters, where
# the host gives the guest a PMU (kvm.enable_pmu). Built by both scripts.
FROM ri3-vm
USER root
RUN pacman -S --noconfirm --needed picom mpv xorg-xrandr xorg-xinput perf && pacman -Scc --noconfirm
