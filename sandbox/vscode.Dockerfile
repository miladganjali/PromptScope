
# VS Code (desktop image only), with the Claude Code and Cline extensions in the shared
# extensions folder. (GitHub Copilot Chat ships with VS Code.) Appended to agents.Dockerfile.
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
