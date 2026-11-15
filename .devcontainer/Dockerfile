# syntax=docker/dockerfile:1

# Stage 1: the toolchain, prebuilt in esp-dev (emobotics/ci-images): CI's esp-ci (the `esp`
# toolchain 1.100.0.0 for both boards, esp-clang, esp-llvm's ld.lld, Miri) plus espflash,
# probe-rs, ESP-IDF, openocd and gdb, so a developer builds with exactly what CI builds with.
# Keep the tag in step with .forgejo/workflows/ci.yml's esp-ci.
FROM registry:3000/emobotics/ci-images/esp-dev:v6 AS toolchain

# Stage 2: the clco base container.
# Despite the image name, this is NOT a Claude Code redistribution — it's the clco
# dev environment (source: emobotics/claude-container): fj/fj-ex, RTK, gh and the
# clco conventions, with Claude Code installed via the official installer
# (claude.ai/install.sh). Built + published to registry:3000, rebuilt weekly;
# org-internal tooling with no upstream image, so it lives here like the other
# clco/CI images. Same base every clco repo's devcontainer uses.
FROM registry:3000/emobotics/claude-code:latest

USER root

# ── System packages (only what's NOT in base image) ──────────────
# libudev-dev / libusb-1.0-0-dev: espflash, probe-rs and openocd (serial + USB).
# python3 + pypng + lz4: the `lvgl` example's oxivgl-sys/oxivgl build scripts
#   run LVGL's `LVGLImage.py` (converts a bundled image asset), which imports
#   the `png` (pypng) and `lz4` modules.
RUN apt-get update && apt-get install -y --no-install-recommends \
        libudev-dev \
        libusb-1.0-0-dev \
        python3 python3-pip \
    && pip3 install --no-cache-dir --break-system-packages pypng lz4 \
    && rm -rf /var/lib/apt/lists/*

# ── Toolchain, from esp-dev ──────────────────────────────────────
# rustup (stable, nightly with Miri, esp 1.100.0.0 with esp-clang), cargo and its tools
# (espflash, probe-rs), /opt/esp-llvm, ESP-IDF, and /opt/esp-env.sh, which names every path
# inside them and the image's ESP_TOOLCHAIN and linker. No ESP GCC.
COPY --from=toolchain --chown=claude:claude /opt/rustup /opt/rustup
COPY --from=toolchain --chown=claude:claude /opt/cargo /opt/cargo
COPY --from=toolchain --chown=claude:claude /opt/esp /opt/esp
COPY --from=toolchain --chown=claude:claude /opt/miri-cache /opt/miri-cache
COPY --from=toolchain /opt/esp-llvm /opt/esp-llvm
COPY --from=toolchain /opt/esp-env.sh /opt/esp-env.sh

# MIRI_SYSROOT and the rest of the toolchain's environment come from /opt/esp-env.sh, which every
# shell sources below: a copy of its path here was what kept Miri broken in esp-dev v5.
ENV PATH="/opt/cargo/bin:${PATH}" \
    RUSTUP_HOME=/opt/rustup \
    CARGO_HOME=/opt/cargo

# ── scrcpy: panel video off the bench phone's camera ─────────────
# The bench phone watches the boards' displays. Stills answer "what is on the
# panel"; video answers "when" — boot-to-first-pixel, tearing, flicker, and the
# frame where something changed, lined up against the serial transcript.
# `tools/panel-video.sh` wraps it and `tools/README.md` documents the flags.
#
# The upstream prebuilt, not Debian's package: bookworm's scrcpy predates the
# camera source entirely (it arrived in 2.2), and this build bundles SDL 3, the
# ffmpeg libraries and libusb, so it pulls in no apt dependency at all. Pinned
# by the sha256 of the archive actually verified on this bench.
#
# The bundled `adb` is DELETED, and that is not tidiness. scrcpy prefers the adb
# sitting next to its own binary over the one on PATH — verified by removing it
# and watching scrcpy still reach for that path — and the bundled one is
# 37.0.0 against the base image's 29.0.6. Two adb builds on one machine means
# each kills the other's server on sight, which would break the `phone-camera`
# skill mid-capture. So: one adb, named explicitly via $ADB.
USER root
ARG SCRCPY_VERSION=4.1
ARG SCRCPY_SHA256=ad56ae8bfeedf41e824945c11dbf55fcb092b3e615b9b486f48a50e30d389635
RUN curl -fsSL -o /tmp/scrcpy.tar.gz \
        "https://github.com/Genymobile/scrcpy/releases/download/v${SCRCPY_VERSION}/scrcpy-linux-x86_64-v${SCRCPY_VERSION}.tar.gz" \
    && echo "${SCRCPY_SHA256}  /tmp/scrcpy.tar.gz" | sha256sum -c - \
    && mkdir -p /opt/scrcpy \
    && tar xzf /tmp/scrcpy.tar.gz -C /opt/scrcpy --strip-components=1 \
    && rm -f /tmp/scrcpy.tar.gz /opt/scrcpy/adb \
    && ln -sf /opt/scrcpy/scrcpy /usr/local/bin/scrcpy \
    && chmod -R a+rX /opt/scrcpy

# scrcpy resolves `scrcpy-server` relative to its REAL path, so the symlink
# above is fine; only the adb it shells out to needs naming.
ENV ADB=/usr/bin/adb

USER claude
# Non-interactive tool calls read ~/.clco-env, interactive shells ~/.bashrc.
RUN printf '%s\n' \
      'export RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo' \
      '. /opt/esp-env.sh' \
      | tee -a "$HOME/.bashrc" >> "$HOME/.clco-env"
