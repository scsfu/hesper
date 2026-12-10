FROM ghcr.io/archlinux/archlinux:base-devel

SHELL ["/bin/bash", "-euo", "pipefail", "-c"]

RUN shopt -s inherit_errexit \
 && mirrors=( \
      'https://fastly.mirror.pkgbuild.com/$repo/os/$arch' \
      'https://geo.mirror.pkgbuild.com/$repo/os/$arch' \
      'https://mirrors.kernel.org/archlinux/$repo/os/$arch' \
    ) \
 && write_mirrorlist() { \
      local start=$1 i idx; \
      : > /etc/pacman.d/mirrorlist; \
      for ((i = 0; i < ${#mirrors[@]}; i++)); do \
        idx=$(( (start + i) % ${#mirrors[@]} )); \
        printf 'Server = %s\n' "${mirrors[idx]}" >> /etc/pacman.d/mirrorlist; \
      done; \
    } \
 && sed -i -E 's/^[[:space:]]*CheckSpace/#CheckSpace/' /etc/pacman.conf \
 && if grep -qE '^[[:space:]]*#?[[:space:]]*ParallelDownloads' /etc/pacman.conf; then \
      sed -i -E 's/^[[:space:]]*#?[[:space:]]*ParallelDownloads.*/ParallelDownloads = 10/' /etc/pacman.conf; \
    else \
      sed -i '/^\[options\]/a ParallelDownloads = 10' /etc/pacman.conf; \
    fi \
 && sed -i '/^\[options\]/a NoExtract = usr/share/doc/* usr/share/gtk-doc/* usr/share/help/* usr/share/man/* usr/share/info/*' /etc/pacman.conf \
 && pkgs=( \
      git rust clang cargo-nextest \
      gtk4 libadwaita libpipewire ffmpeg blueprint-compiler glib2-devel \
    ) \
 && for attempt in 1 2 3; do \
      write_mirrorlist $((attempt - 1)); \
      if [ "$attempt" -eq 1 ]; then \
        pacman -Syu --noconfirm --needed --noprogressbar "${pkgs[@]}" && break; \
      else \
        rm -f /var/lib/pacman/db.lck; \
        if [ "$attempt" -eq 2 ]; then \
          rm -rf /var/cache/pacman/pkg/*.part /var/cache/pacman/pkg/*.sig /var/cache/pacman/pkg/download-*; \
        else \
          find /var/cache/pacman/pkg -mindepth 1 -delete; \
        fi; \
        pacman -Syy --noconfirm --needed --noprogressbar archlinux-keyring \
          && pacman -Su --noconfirm --needed --noprogressbar "${pkgs[@]}" \
          && break; \
      fi; \
      [ "$attempt" -eq 3 ] && exit 1; \
      sleep $((attempt * 5)); \
    done \
 && find /var/cache/pacman/pkg -mindepth 1 -delete \
 && find /var/lib/pacman/sync -mindepth 1 -delete

# 构建期自检工具链与 9 个核心直接库的 ABI 指纹，异常时阻断坏镜像推送
RUN shopt -s inherit_errexit \
 && rustc -vV \
 && cargo -V \
 && cargo nextest --version \
 && clang --version \
 && blueprint-compiler --version \
 && pc_libs=( \
      glib-2.0 gtk4 libadwaita-1 libpipewire-0.3 \
      libavcodec libavformat libavutil libswscale libswresample \
    ) \
 && so_libs=( \
      libglib-2.0.so libgtk-4.so libadwaita-1.so libpipewire-0.3.so \
      libavcodec.so libavformat.so libavutil.so libswscale.so libswresample.so \
    ) \
 && abi_entries=() \
 && for pc in "${pc_libs[@]}"; do \
      ver=$(pkg-config --modversion "$pc"); \
      [ -n "$ver" ] || { echo "Empty pkg-config version for: $pc" >&2; exit 1; }; \
      if [[ "$ver" =~ ^([0-9]+\.[0-9]+) ]]; then \
        minor="${BASH_REMATCH[1]}"; \
      else \
        minor="$ver"; \
      fi; \
      abi_entries+=("pc:${pc}=${minor}"); \
    done \
 && for lib in "${so_libs[@]}"; do \
      so="/usr/lib/${lib}"; \
      [ -e "$so" ] || { echo "Missing shared library: $so" >&2; exit 1; }; \
      soname=$(LC_ALL=C readelf -d "$so" | awk '/\(SONAME\)/ { gsub(/^\[|\]$/, "", $NF); print $NF; exit }'); \
      [ -n "$soname" ] || { echo "Failed to extract SONAME from $so" >&2; exit 1; }; \
      abi_entries+=("so:${soname}"); \
    done \
 && printf '%s\n' "${abi_entries[@]}" | LC_ALL=C sort > /etc/hesper-ci-abi.txt \
 && sha256sum /etc/hesper-ci-abi.txt | cut -c1-12 > /etc/hesper-ci-abi.hash
