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
