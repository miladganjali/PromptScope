# PromptScope sandbox: a Linux desktop (noVNC) with AI coding agents, whose only way out
# is the PromptScope intercept proxy on the host. Built by `promptscope sandbox build`.

FROM debian:bookworm-slim

ENV DEBIAN_FRONTEND=noninteractive LANG=C.UTF-8 LC_ALL=C.UTF-8

RUN apt-get update && apt-get install -y --no-install-recommends \
        ca-certificates curl gnupg git less nano procps python3 python3-venv pipx \
        iptables libnss3-tools xdg-utils dbus-x11 \
        xvfb x11vnc novnc websockify \
        xfce4 xfce4-terminal xfce4-taskmanager thunar mousepad \
        fonts-dejavu fonts-noto-color-emoji \
        firefox-esr \
        libsecret-1-0 libgbm1 libasound2 libxkbfile1 \
    && rm -rf /var/lib/apt/lists/*

# Node.js 24 (it honours HTTPS_PROXY when NODE_USE_ENV_PROXY=1).
RUN curl -fsSL https://deb.nodesource.com/setup_24.x | bash - \
    && apt-get install -y --no-install-recommends nodejs \
    && rm -rf /var/lib/apt/lists/*

# CLI agents.
RUN npm install -g --no-fund --no-audit \
        @anthropic-ai/claude-code @openai/codex @google/gemini-cli @github/copilot opencode-ai \
    && npm cache clean --force
RUN PIPX_HOME=/opt/pipx PIPX_BIN_DIR=/usr/local/bin pipx install mistral-vibe \
    || echo "mistral-vibe could not be installed; skipping"

# VS Code with AI extensions in a shared extensions folder.
RUN curl -fsSL https://packages.microsoft.com/keys/microsoft.asc | gpg --dearmor -o /usr/share/keyrings/microsoft.gpg \
    && echo "deb [arch=amd64 signed-by=/usr/share/keyrings/microsoft.gpg] https://packages.microsoft.com/repos/code stable main" \
        > /etc/apt/sources.list.d/vscode.list \
    && apt-get update && apt-get install -y --no-install-recommends code \
    && rm -rf /var/lib/apt/lists/*
RUN mkdir -p /opt/vscode-ext \
    && for ext in anthropic.claude-code GitHub.copilot-chat saoudrizwan.claude-dev RooVeterinaryInc.roo-cline; do \
         /usr/bin/code --no-sandbox --user-data-dir /tmp/vscode-root --extensions-dir /opt/vscode-ext \
           --install-extension "$ext" --force || echo "could not install $ext"; \
       done \
    && rm -rf /tmp/vscode-root

# The user that runs the desktop and the agents (no sudo), and the user that owns the
# proxy token and is the only one allowed to reach the host.
RUN useradd -m -s /bin/bash -u 1000 agent \
    && useradd -r -s /usr/sbin/nologin psrelay \
    && mkdir -p /workspace /etc/promptscope \
    && chown agent:agent /workspace \
    && chown -R agent:agent /opt/vscode-ext

# VS Code wrapper: shared extensions, no Chromium sandbox (not available in a container)
# and the proxy for the Chromium side.
COPY <<'EOF' /usr/local/bin/code
#!/bin/sh
exec /usr/bin/code --no-sandbox --extensions-dir /opt/vscode-ext \
  --proxy-server=http://127.0.0.1:3128 "$@"
EOF

# Proxy and CA settings for everything the agent user starts.
COPY <<'EOF' /etc/promptscope/agent.env
HTTP_PROXY=http://127.0.0.1:3128
HTTPS_PROXY=http://127.0.0.1:3128
http_proxy=http://127.0.0.1:3128
https_proxy=http://127.0.0.1:3128
NO_PROXY=localhost,127.0.0.1
no_proxy=localhost,127.0.0.1
NODE_USE_ENV_PROXY=1
NODE_EXTRA_CA_CERTS=/etc/promptscope/ca.pem
SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt
REQUESTS_CA_BUNDLE=/etc/ssl/certs/ca-certificates.crt
CURL_CA_BUNDLE=/etc/ssl/certs/ca-certificates.crt
CODEX_CA_CERTIFICATE=/etc/promptscope/ca.pem
PIP_CERT=/etc/ssl/certs/ca-certificates.crt
LANG=C.UTF-8
LC_ALL=C.UTF-8
DONT_PROMPT_WSL_INSTALL=1
ENABLE_TOOL_SEARCH=true
EOF
RUN sed 's/^/export /' /etc/promptscope/agent.env > /etc/profile.d/promptscope.sh

# Firefox: trust the CA and use the proxy.
COPY <<'EOF' /etc/firefox/policies/policies.json
{
  "policies": {
    "Certificates": { "Install": ["/etc/promptscope/ca.pem"] },
    "Proxy": { "Mode": "manual", "HTTPProxy": "127.0.0.1:3128", "UseHTTPProxyForAllProtocols": true, "Locked": true },
    "DisableTelemetry": true,
    "DontCheckDefaultBrowser": true
  }
}
EOF

# The relay: listens on 127.0.0.1:3128 inside the sandbox and adds the proxy token on the
# way to PromptScope, so apps need no credentials and never see the token.
COPY <<'EOF' /usr/local/lib/promptscope-relay.py
import asyncio, base64, os, sys

UP_HOST = os.environ["PS_HOST_IP"]
UP_PORT = int(os.environ["PS_PROXY_PORT"])
AUTH = b"Proxy-Authorization: Basic " + base64.b64encode(
    b"promptscope:" + os.environ["PS_TOKEN"].encode()) + b"\r\n"

async def pipe(r, w):
    try:
        while data := await r.read(65536):
            w.write(data)
            await w.drain()
    except Exception:
        pass
    finally:
        try:
            w.close()
        except Exception:
            pass

async def handle(cr, cw):
    try:
        head = await cr.readuntil(b"\r\n\r\n")
    except Exception:
        cw.close()
        return
    lines = head.split(b"\r\n")
    connect = lines[0].upper().startswith(b"CONNECT ")
    keep = [l for l in lines[1:] if l and not l.lower().startswith(
        (b"proxy-authorization:", b"proxy-connection:", b"connection:"))]
    if not connect:
        # One request per connection, so every request carries the token.
        keep.append(b"Connection: close")
    new_head = lines[0] + b"\r\n" + b"".join(l + b"\r\n" for l in keep) + AUTH + b"\r\n"
    try:
        ur, uw = await asyncio.open_connection(UP_HOST, UP_PORT)
    except Exception:
        cw.write(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 41\r\n\r\nPromptScope is not running on the host.\r\n")
        await cw.drain()
        cw.close()
        return
    uw.write(new_head)
    await uw.drain()
    await asyncio.gather(pipe(cr, uw), pipe(ur, cw))

async def main():
    server = await asyncio.start_server(handle, "127.0.0.1", 3128)
    async with server:
        await server.serve_forever()

asyncio.run(main())
EOF

COPY <<'EOF' /usr/local/bin/promptscope-entrypoint
#!/bin/bash
# Runs as root: trust the CA, lock the network down, start the relay, then start the
# desktop as the agent user.
set -euo pipefail
# PromptScope writes this run's token to a root-only file just after the container starts.
for i in $(seq 1 100); do [ -s /run/promptscope-token ] && break; sleep 0.1; done
[ -s /run/promptscope-token ] || { echo "no proxy token from PromptScope" >&2; exit 1; }
PS_TOKEN="$(cat /run/promptscope-token)"; rm -f /run/promptscope-token
: "${PS_CA_PEM:?PS_CA_PEM is not set}"
printf '%s\n' "$PS_CA_PEM" > /etc/promptscope/ca.pem
chmod 644 /etc/promptscope/ca.pem
unset PS_CA_PEM
PS_PROXY_PORT="${PS_PROXY_PORT:-8899}"
PS_HOST_IP="$(getent ahostsv4 host.docker.internal | awk 'NR==1{print $1}')"
[ -n "$PS_HOST_IP" ] || { echo "host.docker.internal does not resolve" >&2; exit 1; }

# CA: system store (curl, python, git, VS Code), NSS (Chromium/Electron), Firefox policy.
cp /etc/promptscope/ca.pem /usr/local/share/ca-certificates/promptscope-sandbox.crt
update-ca-certificates >/dev/null

# Firewall: nothing leaves the sandbox except the relay's connection to PromptScope.
for t in iptables ip6tables; do
  $t -F OUTPUT 2>/dev/null || true
  $t -P OUTPUT DROP 2>/dev/null || true
  $t -A OUTPUT -o lo -j ACCEPT 2>/dev/null || true
  $t -A OUTPUT -m conntrack --ctstate ESTABLISHED,RELATED -j ACCEPT 2>/dev/null || true
done
iptables -A OUTPUT -p tcp -d "$PS_HOST_IP" --dport "$PS_PROXY_PORT" -m owner --uid-owner psrelay -j ACCEPT

# Relay, as psrelay. The token is passed only to it.
PS_HOST_IP="$PS_HOST_IP" PS_PROXY_PORT="$PS_PROXY_PORT" PS_TOKEN="$PS_TOKEN" \
  setpriv --reuid=psrelay --regid=psrelay --clear-groups python3 /usr/local/lib/promptscope-relay.py &
unset PS_TOKEN

# First-run files in the agent's home (the home is a volume that keeps sign-ins).
runuser -u agent -- bash -s <<'SETUP'
set -e
mkdir -p ~/.pki/nssdb ~/.config/Code/User ~/Desktop
[ -f ~/.pki/nssdb/cert9.db ] || certutil -d sql:$HOME/.pki/nssdb -N --empty-password
certutil -d sql:$HOME/.pki/nssdb -D -n "PromptScope sandbox CA" 2>/dev/null || true
certutil -d sql:$HOME/.pki/nssdb -A -n "PromptScope sandbox CA" -t "C,," -i /etc/promptscope/ca.pem
[ -f ~/.config/Code/User/settings.json ] || cat > ~/.config/Code/User/settings.json <<'JSON'
{
  "http.proxy": "http://127.0.0.1:3128",
  "http.proxyStrictSSL": true,
  "http.systemCertificates": true,
  "telemetry.telemetryLevel": "off",
  "window.titleBarStyle": "custom"
}
JSON
for app in agent-terminal com.microsoft.VSCode firefox-esr; do
  [ -f "/usr/share/applications/$app.desktop" ] && cp -f "/usr/share/applications/$app.desktop" ~/Desktop/ && chmod +x ~/Desktop/$app.desktop || true
done
SETUP

# Anything the build could not download is installed on first start, through PromptScope.
runuser -u agent -- env -i HOME=/home/agent USER=agent PATH=/home/agent/.local/bin:/usr/local/bin:/usr/bin:/bin \
  $(cat /etc/promptscope/agent.env | xargs) bash -c '
    log=~/.cache/promptscope-first-start.log; mkdir -p ~/.cache
    # (GitHub Copilot Chat ships with VS Code.)
    for ext in anthropic.claude-code saoudrizwan.claude-dev; do
      ls /opt/vscode-ext | grep -qi "^${ext}-" || code --install-extension "$ext" >>"$log" 2>&1
    done
    command -v vibe >/dev/null || pipx install mistral-vibe >>"$log" 2>&1
  ' &

# Desktop.
exec runuser -u agent -- env -i HOME=/home/agent USER=agent SHELL=/bin/bash \
  PATH=/home/agent/.local/bin:/usr/local/bin:/usr/bin:/bin DISPLAY=:1 \
  $(cat /etc/promptscope/agent.env | xargs) \
  bash -c '
    cd /workspace
    Xvfb :1 -screen 0 1600x900x24 -nolisten tcp &
    sleep 1
    dbus-launch --exit-with-session startxfce4 >/tmp/xfce.log 2>&1 &
    x11vnc -display :1 -forever -shared -nopw -localhost -rfbport 5900 -quiet >/tmp/x11vnc.log 2>&1 &
    exec websockify --web /usr/share/novnc 6080 127.0.0.1:5900
  '
EOF

COPY <<'EOF' /usr/share/applications/agent-terminal.desktop
[Desktop Entry]
Type=Application
Name=Agent terminal
Comment=A terminal in /workspace (claude, codex, gemini, copilot, opencode)
Exec=xfce4-terminal --working-directory=/workspace
Icon=utilities-terminal
Terminal=false
EOF

RUN chmod +x /usr/local/bin/code /usr/local/bin/promptscope-entrypoint \
    && sed -i 's#/usr/share/code/code#/usr/local/bin/code#g' /usr/share/applications/com.microsoft.VSCode*.desktop \
    && ln -sf /usr/share/novnc/vnc.html /usr/share/novnc/index.html

# Clipboard bridge: PromptScope puts text and screenshots on the desktop's clipboard.
RUN apt-get update && apt-get install -y --no-install-recommends xclip && rm -rf /var/lib/apt/lists/*

WORKDIR /workspace
EXPOSE 6080
ENTRYPOINT ["/usr/local/bin/promptscope-entrypoint"]
