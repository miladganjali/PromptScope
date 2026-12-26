//! PromptScope: see exactly what your AI coding agent sends to the model.
//!
//! A local proxy that sits between an agent (Claude Code, Codex, Gemini CLI, …) and its
//! provider, forwards everything unchanged (optionally through a company HTTP proxy) and
//! writes a readable Markdown capture of every model call.

pub mod accounts;
pub mod agents;
pub mod browser;
pub mod capture;
pub mod cleanup;
pub mod cli;
pub mod clipboard;
pub mod compose;
pub mod egress;
pub mod group;
pub mod gui;
pub mod host;
pub mod launch;
pub mod local;
pub mod mcp;
pub mod mic;
pub mod mitm;
pub mod net;
pub mod notify;
pub mod plugins;
pub mod prices;
pub mod projects;
pub mod proxy;
pub mod render;
pub mod sandbox;
pub mod session;
pub mod settings;
pub mod shorten;
pub mod usage;
pub mod usage_index;
