# The virtual machine of tests/vm with what tests/perf/monitor.sh compares ri3 with that ri3-dev does not have already
# (Xorg and i3 it has): picom, the compositor many i3 users run. Built by tests/perf/monitor.sh.
FROM ri3-vm
USER root
RUN pacman -S --noconfirm --needed picom && pacman -Scc --noconfirm
