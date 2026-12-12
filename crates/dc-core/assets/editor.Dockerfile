# devcontainer.hx editor image: the pinned Steel Helix, forge, the curated
# grammars, notify.hx and this plugin (with its native library),
# all under /opt/hx-steel. Built once per machine; its content is copied into
# a named volume that dev containers mount read-only.
#
# bullseye (glibc 2.31) so the binaries run in Debian 11+/Ubuntu 20.04+ images.
FROM rust:1.90-bullseye AS build
ARG HELIX_REPO
ARG HELIX_REV
ARG STEEL_REPO
ARG STEEL_REV
ARG JOBS=2
ENV CARGO_BUILD_JOBS=$JOBS CARGO_PROFILE_RELEASE_DEBUG=0 \
    CARGO_NET_GIT_FETCH_WITH_CLI=true RUSTUP_TOOLCHAIN=1.90.0

RUN git clone --filter=blob:none "$HELIX_REPO" /src/helix \
 && git -C /src/helix checkout --quiet "$HELIX_REV"

RUN cargo install --locked --root /opt/hx-steel --git "$STEEL_REPO" --rev "$STEEL_REV" \
      steel-interpreter steel-forge cargo-steel-lib \
 && rm -rf /usr/local/cargo/registry/src

RUN cd /src/helix && HELIX_DISABLE_AUTO_GRAMMAR_BUILD=1 \
    cargo install --locked --root /opt/hx-steel --path helix-term --features steel,git \
 && rm -rf /usr/local/cargo/registry/src

# Runtime + curated grammars (a failing grammar host must not fail the build).
RUN cp -R /src/helix/runtime /opt/hx-steel/runtime \
 && rm -rf /opt/hx-steel/runtime/grammars && mkdir -p /opt/hx-steel/runtime/grammars /tmp/gcfg/helix \
 && ln -s /opt/hx-steel/runtime /tmp/gcfg/helix/runtime \
 && printf '%s\n' 'use-grammars = { only = [' \
      '"rust", "toml", "json", "yaml", "markdown", "markdown_inline", "bash",' \
      '"python", "javascript", "typescript", "tsx", "scheme", "dockerfile",' \
      '"git-commit", "git-rebase", "git-config", "diff", "comment", "regex", "html", "css", "c", "make", "go"' \
      '] }' > /tmp/gcfg/helix/languages.toml \
 && (XDG_CONFIG_HOME=/tmp/gcfg HELIX_RUNTIME=/opt/hx-steel/runtime /opt/hx-steel/bin/hx --grammar fetch || true) \
 && (XDG_CONFIG_HOME=/tmp/gcfg HELIX_RUNTIME=/opt/hx-steel/runtime /opt/hx-steel/bin/hx --grammar build || true) \
 && rm -rf /opt/hx-steel/runtime/grammars/sources /tmp/gcfg

# Plugins into a Steel home inside the volume. Users get a writable home of
# their own whose cogs/native entries link here (the fork writes into
# $STEEL_HOME/cogs/helix at start-up).
# Then the container side of SSH agent and git credential forwarding, built
# in forge's cargo target. Selecting dc-native too gives the dependencies the
# same features as forge's build, so only the two binaries are compiled.
ENV STEEL_HOME=/opt/hx-steel/steel PATH=/opt/hx-steel/bin:$PATH
COPY plugin /src/plugin
RUN mkdir -p $STEEL_HOME && cd /src/plugin && forge install --force \
 && test -f $STEEL_HOME/native/libdc_native.so \
 && ls $STEEL_HOME/native $STEEL_HOME/cogs \
 && t=$(echo $STEEL_HOME/target/*) && test -d "$t" \
 && CARGO_TARGET_DIR="$t" cargo build --release --locked -p dc-core -p dc-native --bins \
 && install -m 755 "$t/release/dc-relay" "$t/release/dc-git-credential" /opt/hx-steel/bin/ \
 && rm -rf $STEEL_HOME/cached-modules $STEEL_HOME/target /usr/local/cargo/registry/src

FROM debian:bullseye-slim
COPY --from=build /opt/hx-steel /opt/hx-steel
ARG STAMP
RUN printf '%s\n' "$STAMP" > /opt/hx-steel/.stamp
CMD ["/opt/hx-steel/bin/hx", "--version"]
