# PromptScope sandbox, base images, whose only way out is the PromptScope intercept proxy
# on the host, with the open-source CLI agents. Two targets:
#   terminal  bash and the CLI agents, no desktop (an invisible X server keeps the
#             clipboard working, so text and screenshots can be pasted into the agents);
#   desktop   the terminal image plus a Linux desktop in the browser (noVNC) and Firefox.
#
# Published as ghcr.io/miladganjali/promptscope-sandbox-base:<first 12 hex digits of this
# file's SHA-256> (desktop) and :<same>-terminal by .github/workflows/sandbox-image.yml.
# Everything in them is open source and may be redistributed. Proprietary tools (VS Code,
# Claude Code, Copilot) are not in them: agents.Dockerfile installs them on the user's
# machine, from their vendors.

FROM debian:bookworm-slim AS terminal

LABEL org.opencontainers.image.source="https://github.com/miladganjali/PromptScope" \
      org.opencontainers.image.description="PromptScope sandbox base: a Linux sandbox whose only way out is PromptScope"

ENV DEBIAN_FRONTEND=noninteractive LANG=C.UTF-8 LC_ALL=C.UTF-8

# xvfb and xclip: the clipboard bridge (PromptScope puts text and screenshots there).
RUN apt-get update && apt-get install -y --no-install-recommends \
        ca-certificates curl gnupg git less nano procps python3 python3-venv pipx \
        iptables xvfb xclip \
    && rm -rf /var/lib/apt/lists/*

# Node.js 24 (it honours HTTPS_PROXY when NODE_USE_ENV_PROXY=1).
RUN curl -fsSL https://deb.nodesource.com/setup_24.x | bash - \
    && apt-get install -y --no-install-recommends nodejs \
    && rm -rf /var/lib/apt/lists/*

# Open-source CLI agents.
RUN npm install -g --no-fund --no-audit @openai/codex @google/gemini-cli opencode-ai \
    && npm cache clean --force
RUN PIPX_HOME=/opt/pipx PIPX_BIN_DIR=/usr/local/bin pipx install mistral-vibe \
    || echo "mistral-vibe could not be installed; skipping"

# The user that runs the desktop and the agents (no sudo), and the user that owns the
# proxy token and is the only one allowed to reach the host.
RUN useradd -m -s /bin/bash -u 1000 agent \
    && useradd -r -s /usr/sbin/nologin psrelay \
    && mkdir -p /workspace /etc/promptscope \
    && mkdir -p /opt/vscode-ext \
    && chown agent:agent /workspace /opt/vscode-ext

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
# A shell opened for a named account (PROMPTSCOPE_ACCOUNT, see promptscope-shell) names it
# to the relay as the proxy user, so PromptScope can tag that account's calls. The password
# is a fixed word, not a secret: Node sends no proxy credentials without one.
RUN sed 's/^/export /' /etc/promptscope/agent.env > /etc/profile.d/promptscope.sh \
    && printf '%s\n' \
       'case "$PROMPTSCOPE_ACCOUNT" in' \
       '  ""|*[!a-z0-9-]*) ;;' \
       '  *) for v in HTTP_PROXY HTTPS_PROXY http_proxy https_proxy; do' \
       '       export "$v=http://$PROMPTSCOPE_ACCOUNT:account@127.0.0.1:3128"; done ;;' \
       'esac' >> /etc/profile.d/promptscope.sh

# The relay: listens on 127.0.0.1:3128 inside the sandbox and adds the proxy token on the
# way to PromptScope, so apps need no credentials and never see the token.
COPY <<'EOF' /usr/local/lib/promptscope-relay.py
import asyncio, base64, os, re, sys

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

SLUG = re.compile(rb"[a-z0-9][a-z0-9-]{0,31}")

def account(lines):
    """The proxy user a client named (a shell opened for an account), if it is a slug."""
    for l in lines:
        if l.lower().startswith(b"proxy-authorization:"):
            v = l.split(b":", 1)[1].strip()
            if v[:6].lower() == b"basic ":
                try:
                    user = base64.b64decode(v[6:].strip()).split(b":", 1)[0]
                except Exception:
                    return None
                return user if SLUG.fullmatch(user) and user != b"promptscope" else None
    return None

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
    keep = [l for l in keep if not l.lower().startswith(b"x-promptscope-account:")]
    acct = account(lines[1:])
    if acct:
        keep.append(b"X-PromptScope-Account: " + acct)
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
# desktop (desktop image) or just the clipboard's X server (terminal image) as the agent
# user.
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
if command -v certutil >/dev/null; then
  [ -f ~/.pki/nssdb/cert9.db ] || certutil -d sql:$HOME/.pki/nssdb -N --empty-password
  certutil -d sql:$HOME/.pki/nssdb -D -n "PromptScope sandbox CA" 2>/dev/null || true
  certutil -d sql:$HOME/.pki/nssdb -A -n "PromptScope sandbox CA" -t "C,," -i /etc/promptscope/ca.pem
fi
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
    if [ -x /usr/bin/code ]; then
      for ext in anthropic.claude-code saoudrizwan.claude-dev; do
        ls /opt/vscode-ext | grep -qi "^${ext}-" || code --install-extension "$ext" >>"$log" 2>&1
      done
    fi
    command -v vibe >/dev/null || pipx install mistral-vibe >>"$log" 2>&1
  ' &

# Terminal image: only an X server nobody sees, for the clipboard. Work happens through
# `docker exec` (PromptScope's Open terminal).
if ! command -v startxfce4 >/dev/null; then
  exec runuser -u agent -- env -i HOME=/home/agent USER=agent SHELL=/bin/bash \
    PATH=/home/agent/.local/bin:/usr/local/bin:/usr/bin:/bin DISPLAY=:1 \
    $(cat /etc/promptscope/agent.env | xargs) \
    bash -c '
      Xvfb :1 -screen 0 1280x800x24 -nolisten tcp >/tmp/xvfb.log 2>&1 &
      exec sleep infinity
    '
fi

# Desktop. Its VNC password is new for each start: web pages in the user's browser may
# connect to 127.0.0.1, so without one any of them could open the desktop. PromptScope
# reads it from the root-only file and puts it in the link it opens.
VNC_PASS="$(head -c 6 /dev/urandom | base64 | tr '+/' 'xy')"
( umask 077; printf '%s' "$VNC_PASS" > /run/promptscope-vnc-password )
install -d -o agent -g agent -m 700 /run/promptscope-vnc
x11vnc -storepasswd "$VNC_PASS" /run/promptscope-vnc/passwd >/dev/null 2>&1
chown agent:agent /run/promptscope-vnc/passwd
chmod 600 /run/promptscope-vnc/passwd
unset VNC_PASS
exec runuser -u agent -- env -i HOME=/home/agent USER=agent SHELL=/bin/bash \
  PATH=/home/agent/.local/bin:/usr/local/bin:/usr/bin:/bin DISPLAY=:1 \
  $(cat /etc/promptscope/agent.env | xargs) \
  bash -c '
    cd /workspace
    Xvfb :1 -screen 0 1600x900x24 -nolisten tcp &
    sleep 1
    dbus-launch --exit-with-session startxfce4 >/tmp/xfce.log 2>&1 &
    x11vnc -display :1 -forever -shared -rfbauth /run/promptscope-vnc/passwd -localhost -rfbport 5900 -quiet >/tmp/x11vnc.log 2>&1 &
    exec websockify --web /usr/share/novnc 6080 127.0.0.1:5900
  '
EOF

# Clipboard keys in the sandbox's terminals. Every shell runs in tmux, which turns Ctrl+V
# into a paste of the text on the sandbox's clipboard, and passes Ctrl+V on to the program
# when the clipboard holds a picture (Claude Code pastes pictures on Ctrl+V). The mouse is
# left to the terminal on your computer, so selecting and copying there goes straight to
# your clipboard. Text a program copies goes to the sandbox's clipboard (and, in terminals
# that allow it, to yours), where PromptScope's Get clipboard picks it up.
RUN apt-get update && apt-get install -y --no-install-recommends tmux \
    && rm -rf /var/lib/apt/lists/*

COPY <<'EOF' /usr/local/bin/promptscope-paste
#!/bin/sh
# Ctrl+V in pane $1: paste text from the clipboard, or pass the key on for a picture.
pane="$1"
t=$(xclip -selection clipboard -o -t TARGETS 2>/dev/null)
if printf '%s\n' "$t" | grep -qx 'image/png'; then
  exec tmux send-keys -t "$pane" C-v
fi
if printf '%s\n' "$t" | grep -qxE 'UTF8_STRING|STRING|TEXT|text/plain.*'; then
  xclip -selection clipboard -o | tr -d '\r' | tmux load-buffer -b promptscope-paste - \
    && exec tmux paste-buffer -p -d -b promptscope-paste -t "$pane"
fi
exec tmux send-keys -t "$pane" C-v
EOF

COPY <<'EOF' /etc/promptscope/tmux.conf
# PromptScope: tmux only for the clipboard keys; it should otherwise stay out of the way.
set -g status off
# The terminal on your computer keeps the mouse (select and copy as usual) and its own
# scrollback: tmux draws on its normal screen, not an alternate one.
set -g mouse off
set -ga terminal-overrides ',*:smcup@:rmcup@'
set -g history-limit 50000
set -g default-terminal screen-256color
set -g destroy-unattached on
set -s escape-time 10
set -s set-clipboard on
set -s copy-command 'xclip -selection clipboard -i'
set-hook -g pane-set-clipboard 'run-shell -b "tmux save-buffer - | xclip -selection clipboard -i"'
bind -n C-v run-shell -b "promptscope-paste '#{pane_id}'"
EOF

COPY <<'EOF' /usr/local/bin/promptscope-shell
#!/bin/sh
# A login shell in /workspace inside tmux (see /etc/promptscope/tmux.conf). Closing the
# terminal ends the shell, as it would without tmux.
# With PROMPTSCOPE_ACCOUNT set (a-z, 0-9, -), Claude Code and Codex keep their sign-in in
# that account's own folders, and its calls are tagged with it. Each account has its own
# tmux server, so terminals of different accounts never share settings.
cd /workspace 2>/dev/null || cd
case "$PROMPTSCOPE_ACCOUNT" in
  ""|*[!a-z0-9-]*) exec tmux -f /etc/promptscope/tmux.conf new-session "bash -l" ;;
esac
a="$PROMPTSCOPE_ACCOUNT"
claude="$HOME/.accounts/$a/claude"
codex="$HOME/.accounts/$a/codex"
mkdir -p "$claude" "$codex"
exec tmux -L "acct-$a" -f /etc/promptscope/tmux.conf new-session \
    -e "PROMPTSCOPE_ACCOUNT=$a" -e "CLAUDE_CONFIG_DIR=$claude" -e "CODEX_HOME=$codex" \
    -e "ANTHROPIC_CUSTOM_HEADERS=X-PromptScope-Account: $a" "bash -l"
EOF

RUN chmod +x /usr/local/bin/promptscope-entrypoint /usr/local/bin/promptscope-paste \
        /usr/local/bin/promptscope-shell

WORKDIR /workspace
ENTRYPOINT ["/usr/local/bin/promptscope-entrypoint"]

# ---------------------------------------------------------------------------- desktop

FROM terminal AS desktop

LABEL org.opencontainers.image.description="PromptScope sandbox base: a Linux desktop whose only way out is PromptScope"

RUN apt-get update && apt-get install -y --no-install-recommends \
        libnss3-tools xdg-utils dbus-x11 \
        x11vnc novnc websockify \
        xfce4 xfce4-terminal xfce4-taskmanager thunar mousepad \
        fonts-dejavu fonts-noto-color-emoji \
        firefox-esr \
        libsecret-1-0 libgbm1 libasound2 libxkbfile1 \
    && rm -rf /var/lib/apt/lists/*

# VS Code wrapper: shared extensions, no Chromium sandbox (not available in a container)
# and the proxy for the Chromium side.
COPY <<'EOF' /usr/local/bin/code
#!/bin/sh
exec /usr/bin/code --no-sandbox --extensions-dir /opt/vscode-ext \
  --proxy-server=http://127.0.0.1:3128 "$@"
EOF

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

COPY <<'EOF' /usr/share/applications/agent-terminal.desktop
[Desktop Entry]
Type=Application
Name=Agent terminal
Comment=A terminal in /workspace (claude, codex, gemini, copilot, opencode)
Exec=xfce4-terminal --working-directory=/workspace -x promptscope-shell
Icon=utilities-terminal
Terminal=false
EOF

RUN chmod +x /usr/local/bin/code \
    && ln -sf /usr/share/novnc/vnc.html /usr/share/novnc/index.html

EXPOSE 6080
