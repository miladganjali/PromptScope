//! The projects open in PromptScope, side by side.
//!
//! They share one sandbox: each project's folder is mounted in it at a path of its own. The
//! first project ever opened is at `/workspace`, as when there was only one; the others are
//! at `/workspaces/<slug>`. A project keeps its path for good, also while it is closed,
//! because agents find their earlier chats by the folder they run in.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::settings::{DEFAULT_PORT, Settings};

/// Where the first project is in the sandbox.
pub const WORKSPACE: &str = "/workspace";
/// The other projects are in here.
const WORKSPACES: &str = "/workspaces";

/// The header the sandbox relay adds to say which project's terminal a request is from.
/// PromptScope removes it before forwarding.
pub const HEADER: &str = "x-promptscope-project";

/// A project and the choices made for it. The choices of the project the window shows are in
/// `Settings`' own fields; `Settings::sync_project` copies them here.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Entry {
    pub dir: PathBuf,
    /// Its short name in the sandbox (a-z, 0-9, -), which no other project has.
    pub slug: String,
    /// Its folder in the sandbox.
    pub path: String,
    /// It has a tab. A closed project keeps its path and choices.
    pub open: bool,
    pub run_in_sandbox: bool,
    pub agent_id: Option<String>,
    pub provider_id: Option<String>,
    pub values: crate::agents::Values,
    pub account: Option<String>,
    /// The logger's port, for an agent on this computer.
    pub port: u16,
}

impl Default for Entry {
    fn default() -> Self {
        Self {
            dir: PathBuf::new(),
            slug: String::new(),
            path: WORKSPACE.into(),
            open: true,
            run_in_sandbox: true,
            agent_id: None,
            provider_id: None,
            values: Default::default(),
            account: None,
            port: DEFAULT_PORT,
        }
    }
}

impl Entry {
    pub fn in_sandbox(&self) -> SandboxProject {
        SandboxProject {
            dir: self.dir.clone(),
            slug: self.slug.clone(),
            path: self.path.clone(),
        }
    }
}

/// A project as the sandbox has it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxProject {
    pub dir: PathBuf,
    pub slug: String,
    pub path: String,
}

impl SandboxProject {
    /// The only project, at `/workspace`.
    pub fn only(dir: PathBuf) -> Self {
        Self {
            slug: slug_for(&dir, &[]),
            dir,
            path: WORKSPACE.into(),
        }
    }

    /// The folder's name, for the user.
    pub fn name(&self) -> String {
        folder_name(&self.dir)
    }

    /// Whether a path in the sandbox is this project's folder or in it.
    pub fn holds(&self, path: &str) -> bool {
        path.strip_prefix(self.path.as_str())
            .is_some_and(|r| r.is_empty() || r.starts_with('/'))
    }
}

/// The project a path in the sandbox belongs to.
pub fn at_path<'a>(projects: &'a [SandboxProject], path: &str) -> Option<&'a SandboxProject> {
    projects.iter().find(|p| p.holds(path))
}

/// The project named `key`: its slug, its path in the sandbox, or its folder's name when only
/// one project has it.
pub fn find<'a>(projects: &'a [SandboxProject], key: &str) -> Option<&'a SandboxProject> {
    let key = key.trim();
    if let Some(p) = projects
        .iter()
        .find(|p| p.slug == key || p.path == key.trim_end_matches('/'))
    {
        return Some(p);
    }
    let mut named = projects
        .iter()
        .filter(|p| p.name().eq_ignore_ascii_case(key));
    named.next().filter(|_| named.next().is_none())
}

/// `shop (/workspace), client (/workspaces/client)`.
pub fn list(projects: &[SandboxProject]) -> String {
    projects
        .iter()
        .map(|p| format!("{} ({})", p.slug, p.path))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The last part of a folder's path, or the whole path for a drive's root.
pub fn folder_name(dir: &Path) -> String {
    dir.file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| dir.display().to_string())
}

/// Whether two paths name the same folder.
pub fn same_dir(a: &Path, b: &Path) -> bool {
    crate::compose::key(a) == crate::compose::key(b)
}

/// A short name for `dir` that is not in `taken`.
fn slug_for(dir: &Path, taken: &[&str]) -> String {
    let mut base = crate::accounts::slugify(&folder_name(dir));
    if base.is_empty() {
        // A name in another alphabet: nothing of it is left.
        base = "project".into();
    }
    base.truncate(28);
    let base = base.trim_end_matches('-').to_string();
    let mut slug = base.clone();
    let mut n = 2;
    while taken.contains(&slug.as_str()) {
        slug = format!("{base}-{n}");
        n += 1;
    }
    slug
}

impl Settings {
    /// The project the window shows.
    fn entry_mut(&mut self) -> Option<&mut Entry> {
        let dir = self.project_dir.clone()?;
        self.projects.iter_mut().find(|e| same_dir(&e.dir, &dir))
    }

    /// Write the shown project's choices to its entry, adding the project when it is not in
    /// the list yet (settings from before there was a list, or a folder just chosen).
    pub fn sync_project(&mut self) {
        let Some(dir) = self.project_dir.clone() else {
            return;
        };
        if self.entry_mut().is_none() {
            let slug = {
                let taken: Vec<&str> = self.projects.iter().map(|e| e.slug.as_str()).collect();
                slug_for(&dir, &taken)
            };
            let path = if self.projects.iter().any(|e| e.path == WORKSPACE) {
                format!("{WORKSPACES}/{slug}")
            } else {
                WORKSPACE.to_string()
            };
            self.projects.push(Entry {
                dir,
                slug,
                path,
                ..Default::default()
            });
        }
        let now = Entry {
            open: true,
            run_in_sandbox: self.run_in_sandbox,
            agent_id: self.agent_id.clone(),
            provider_id: self.provider_id.clone(),
            values: self.values.clone(),
            account: self.account.clone(),
            port: self.port,
            ..Default::default()
        };
        if let Some(e) = self.entry_mut() {
            *e = Entry {
                dir: e.dir.clone(),
                slug: e.slug.clone(),
                path: e.path.clone(),
                ..now
            };
        }
    }

    /// The projects with a tab, in the order they were opened.
    pub fn open_projects(&self) -> Vec<Entry> {
        self.projects.iter().filter(|e| e.open).cloned().collect()
    }

    /// Show the project at `dir`, opening it when it has no tab. A new project starts with
    /// the choices of the one shown before (the account too), and a logger port of its own.
    pub fn show_project(&mut self, dir: &Path) {
        self.sync_project();
        let known = self
            .projects
            .iter()
            .find(|e| same_dir(&e.dir, dir))
            .cloned();
        match known {
            Some(e) => {
                self.project_dir = Some(e.dir);
                self.run_in_sandbox = e.run_in_sandbox;
                self.agent_id = e.agent_id;
                self.provider_id = e.provider_id;
                self.values = e.values;
                self.account = e.account;
                self.port = e.port;
            }
            None => {
                if !self.projects.is_empty() {
                    let used: Vec<u16> = self.projects.iter().map(|e| e.port).collect();
                    let mut port = self.port;
                    while used.contains(&port)
                        || port == self.sandbox_proxy_port
                        || port == self.sandbox_desktop_port
                    {
                        port = port.checked_add(1).unwrap_or(1024);
                    }
                    self.port = port;
                }
                self.project_dir = Some(dir.to_path_buf());
            }
        }
        self.sync_project();
    }

    /// Close the project's tab. Its path in the sandbox and its choices are kept. When it was
    /// the one shown, another open project is shown, if there is one.
    pub fn close_project(&mut self, dir: &Path) {
        self.sync_project();
        let shown = self
            .project_dir
            .as_deref()
            .is_some_and(|d| same_dir(d, dir));
        let at = self.projects.iter().position(|e| same_dir(&e.dir, dir));
        if let Some(i) = at {
            self.projects[i].open = false;
        }
        if !shown {
            return;
        }
        let i = at.unwrap_or(0);
        let next = self.projects[..i]
            .iter()
            .rev()
            .chain(self.projects.iter().skip(i))
            .find(|e| e.open)
            .map(|e| e.dir.clone());
        // Cleared first: showing another project must not write to the closed one.
        self.project_dir = None;
        if let Some(d) = next {
            self.show_project(&d);
        }
    }

    /// The project at `dir` as the sandbox has it, when it was ever opened.
    pub fn project_at(&self, dir: &Path) -> Option<SandboxProject> {
        self.projects
            .iter()
            .find(|e| same_dir(&e.dir, dir))
            .map(Entry::in_sandbox)
    }

    /// The open projects whose agents run in the sandbox: what it starts with.
    pub fn sandbox_projects(&self) -> Vec<SandboxProject> {
        let mut now = self.clone();
        now.sync_project();
        now.projects
            .into_iter()
            .filter(|e| e.open && e.run_in_sandbox)
            .map(|e| e.in_sandbox())
            .collect()
    }

    /// The containers settings of the project at `dir`.
    pub fn containers_of(&self, dir: &Path) -> crate::compose::ProjectContainers {
        self.containers
            .get(&crate::compose::key(dir))
            .cloned()
            .unwrap_or_default()
    }

    /// Each project with its containers settings.
    pub fn with_containers(
        &self,
        projects: &[SandboxProject],
    ) -> Vec<(SandboxProject, crate::compose::ProjectContainers)> {
        projects
            .iter()
            .map(|p| (p.clone(), self.containers_of(&p.dir)))
            .collect()
    }

    /// An account is gone: its projects go back to the usual sign-in.
    pub fn forget_account(&mut self, slug: &str) {
        self.accounts.retain(|a| a.slug != slug);
        if self.account.as_deref() == Some(slug) {
            self.account = None;
        }
        for e in &mut self.projects {
            if e.account.as_deref() == Some(slug) {
                e.account = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        PathBuf::from(format!("/code/{name}"))
    }

    #[test]
    fn settings_from_before_open_as_one_project_at_workspace() {
        let mut s: Settings = serde_json::from_str(
            r#"{"project_dir": "/code/shop", "account": "work", "port": 9000}"#,
        )
        .unwrap();
        s.sync_project();
        assert_eq!(s.projects.len(), 1);
        let e = &s.projects[0];
        assert_eq!((e.slug.as_str(), e.path.as_str()), ("shop", "/workspace"));
        assert_eq!((e.account.as_deref(), e.port), (Some("work"), 9000));
        // Nothing to open: no project appears.
        let mut s = Settings::default();
        s.sync_project();
        assert!(s.projects.is_empty() && s.sandbox_projects().is_empty());
    }

    #[test]
    fn a_new_project_copies_the_account_and_changes_stay_its_own() {
        let mut s = Settings {
            account: Some("work".into()),
            ..Default::default()
        };
        s.show_project(&dir("shop"));
        s.show_project(&dir("client"));
        assert_eq!(s.account.as_deref(), Some("work"));
        assert_ne!(s.projects[0].port, s.port, "each logger has its own port");
        s.account = Some("company".into());
        s.run_in_sandbox = false;
        s.show_project(&dir("shop"));
        assert_eq!(s.account.as_deref(), Some("work"));
        assert!(s.run_in_sandbox);
        s.show_project(&dir("client"));
        assert_eq!(s.account.as_deref(), Some("company"));
        assert!(!s.run_in_sandbox);
        // Only projects that run in the sandbox are in it.
        let slugs: Vec<_> = s.sandbox_projects().into_iter().map(|p| p.slug).collect();
        assert_eq!(slugs, ["shop"]);
        s.forget_account("company");
        assert!(s.account.is_none());
        assert_eq!(s.projects[0].account.as_deref(), Some("work"));
    }

    #[test]
    fn paths_in_the_sandbox_are_safe_unique_and_kept() {
        let mut s = Settings::default();
        for d in ["shop", "a/My App (2)", "b/My App (2)", "Проект", "پروژه"] {
            s.show_project(&dir(d));
        }
        let paths: Vec<_> = s.projects.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "/workspace",
                "/workspaces/my-app-2",
                "/workspaces/my-app-2-2",
                "/workspaces/project",
                "/workspaces/project-2"
            ]
        );
        assert!(
            s.projects
                .iter()
                .all(|e| crate::accounts::valid_slug(&e.slug))
        );
        // Closed and opened again: the same path, so agents find their chats.
        s.close_project(&dir("shop"));
        assert_eq!(s.open_projects().len(), 4);
        s.show_project(&dir("other"));
        assert_eq!(s.projects.last().unwrap().path, "/workspaces/other");
        s.show_project(&dir("shop"));
        assert_eq!(s.projects[0].path, "/workspace");
        assert!(s.projects[0].open);
    }

    #[test]
    fn closing_the_shown_project_shows_another() {
        let mut s = Settings::default();
        s.show_project(&dir("a"));
        s.show_project(&dir("b"));
        s.close_project(&dir("b"));
        assert_eq!(s.project_dir, Some(dir("a")));
        s.close_project(&dir("a"));
        assert_eq!(s.project_dir, None);
        assert!(s.open_projects().is_empty());
        s.sync_project();
        assert!(s.open_projects().is_empty(), "closed ones stay closed");
    }

    #[test]
    fn projects_are_found_by_path_and_name() {
        let mut s = Settings::default();
        for d in ["shop", "x/web", "y/web"] {
            s.show_project(&dir(d));
        }
        let p = s.sandbox_projects();
        assert_eq!(at_path(&p, "/workspace/src").unwrap().slug, "shop");
        assert_eq!(at_path(&p, "/workspaces/web-2").unwrap().slug, "web-2");
        assert_eq!(at_path(&p, "/workspaces/web/a").unwrap().slug, "web");
        assert!(at_path(&p, "/workspacex").is_none() && at_path(&p, "/tmp").is_none());
        assert_eq!(find(&p, "SHOP").unwrap().slug, "shop");
        assert_eq!(find(&p, "web").unwrap().slug, "web");
        assert_eq!(find(&p, "/workspaces/web-2/").unwrap().slug, "web-2");
        assert!(find(&p, "nope").is_none());
    }
}
