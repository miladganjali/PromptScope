# PromptScope sandbox, agents layer: the proprietary tools, which may not be redistributed
# in a public image. PromptScope builds this on your machine on top of the base image
# (base.Dockerfile), so each one is downloaded from its vendor, as installing it yourself
# would. Extra packages from the settings are added after it.

ARG BASE=ghcr.io/miladganjali/promptscope-sandbox-base:latest
FROM ${BASE}

# Claude Code and GitHub Copilot CLI.
RUN npm install -g --no-fund --no-audit @anthropic-ai/claude-code @github/copilot \
    && npm cache clean --force

# VS Code, with the Claude Code and Cline extensions in the shared extensions folder.
# (GitHub Copilot Chat ships with VS Code.)
RUN curl -fsSL https://packages.microsoft.com/keys/microsoft.asc | gpg --dearmor -o /usr/share/keyrings/microsoft.gpg \
    && echo "deb [arch=amd64 signed-by=/usr/share/keyrings/microsoft.gpg] https://packages.microsoft.com/repos/code stable main" \
        > /etc/apt/sources.list.d/vscode.list \
    && apt-get update && apt-get install -y --no-install-recommends code \
    && rm -rf /var/lib/apt/lists/*
RUN for ext in anthropic.claude-code saoudrizwan.claude-dev; do \
         /usr/bin/code --no-sandbox --user-data-dir /tmp/vscode-root --extensions-dir /opt/vscode-ext \
           --install-extension "$ext" --force || echo "could not install $ext"; \
       done \
    && rm -rf /tmp/vscode-root \
    && chown -R agent:agent /opt/vscode-ext \
    && sed -i 's#/usr/share/code/code#/usr/local/bin/code#g' /usr/share/applications/com.microsoft.VSCode*.desktop
