# PromptScope sandbox, agents layer: the proprietary tools, which may not be redistributed
# in a public image. PromptScope builds this on your machine on top of the base image
# (base.Dockerfile), so each one is downloaded from its vendor, as installing it yourself
# would. For the desktop image vscode.Dockerfile follows; then the extra packages and the
# build script from the settings.

ARG BASE=ghcr.io/miladganjali/promptscope-sandbox-base:latest
FROM ${BASE}

# Claude Code and GitHub Copilot CLI.
RUN npm install -g --no-fund --no-audit @anthropic-ai/claude-code @github/copilot \
    && npm cache clean --force

# rtk (Apache-2.0 build): shortens command output for the agents, when that is turned on in
# PromptScope, which then adds rtk's hook to their settings (sandbox.rs). Its telemetry is
# off unless asked for; the variable makes sure.
ENV RTK_TELEMETRY_DISABLED=1
RUN set -e; \
    case "$(dpkg --print-architecture)" in \
        amd64) arch=x86_64; sum=73a40ba6c7a1c4d2dc92f59976dfb043203e52d714d20efc906297a254a7a838 ;; \
        arm64) arch=aarch64; sum=0e36be83aaffe3e7d035547b5c7bd496c27c9b1d0956353ed47fcae39f9f3f08 ;; \
        *) echo "rtk has no build for this computer: left out"; exit 0 ;; \
    esac; \
    curl -fsSL -o /tmp/rtk.tgz "https://github.com/rtk-ai/rtk/releases/download/v1.4.0/rtk-oss-$arch-unknown-linux-musl.tar.gz"; \
    echo "$sum  /tmp/rtk.tgz" | sha256sum -c -; \
    tar -xzf /tmp/rtk.tgz -C /usr/local/bin rtk; \
    chown root:root /usr/local/bin/rtk; \
    install -D -m 644 /dev/null /usr/share/doc/rtk/LICENSE; \
    tar -xzOf /tmp/rtk.tgz LICENSE > /usr/share/doc/rtk/LICENSE; \
    rm /tmp/rtk.tgz; \
    rtk --version
