//! Removing what PromptScope leaves on this computer: `promptscope cleanup`. The Windows
//! installer runs it when PromptScope is uninstalled (not when it is upgraded).
//!
//! The captures are the user's own records, so they are only removed when asked for, and
//! only PromptScope's files: a log folder the user picked may hold other things too.

use std::path::{Path, PathBuf};

use crate::sandbox::DockerLeftovers;

/// Files in the data folder besides the captures.
const APP_FILES: [&str; 3] = [
    crate::mitm::CA_CERT_FILE,
    crate::mitm::CA_KEY_FILE,
    "approved-compose",
];

/// The extensions of one capture's files, after its base name.
const CAPTURE_PARTS: [&str; 4] = [".md", ".request.txt", ".response.txt", ".meta.json"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureFolder {
    pub dir: PathBuf,
    pub captures: usize,
    /// The capture files and the usage index.
    pub files: Vec<PathBuf>,
}

#[derive(Debug)]
pub struct Leftovers {
    /// Folders PromptScope made, removed once they are empty.
    pub folders: Vec<PathBuf>,
    /// The settings file, the sandbox certificate and its key, approved compose files.
    pub app_files: Vec<PathBuf>,
    pub captures: Vec<CaptureFolder>,
    pub docker: DockerLeftovers,
}

impl Leftovers {
    /// Everything on this computer.
    pub fn find() -> Self {
        let settings = crate::settings::Settings::load();
        let mut log_dirs = vec![crate::settings::default_log_dir()];
        if !same_dir(&settings.log_dir(), &log_dirs[0]) {
            log_dirs.push(settings.log_dir());
        }
        Self::find_in(
            crate::settings::settings_path().as_deref(),
            &crate::settings::data_dir(),
            &log_dirs,
            crate::sandbox::docker_leftovers(),
        )
    }

    pub fn find_in(
        settings_file: Option<&Path>,
        data_dir: &Path,
        log_dirs: &[PathBuf],
        docker: DockerLeftovers,
    ) -> Self {
        let mut app_files: Vec<PathBuf> = settings_file
            .filter(|f| f.exists())
            .map(Path::to_path_buf)
            .into_iter()
            .collect();
        app_files.extend(
            APP_FILES
                .iter()
                .map(|f| data_dir.join(f))
                .filter(|f| f.exists()),
        );
        let mut folders = vec![];
        if let Some(config) = settings_file.and_then(Path::parent) {
            folders.push(config.to_path_buf());
        }
        // The default log folder, then the data folder and the app's own folder above them.
        if let Some(d) = log_dirs.first() {
            folders.push(d.clone());
        }
        folders.push(data_dir.to_path_buf());
        if let Some(root) = data_dir.parent().filter(|p| is_app_folder(p)) {
            folders.push(root.to_path_buf());
        }
        if let Some(root) = settings_file
            .and_then(Path::parent)
            .and_then(Path::parent)
            .filter(|p| is_app_folder(p))
        {
            folders.push(root.to_path_buf());
        }
        Leftovers {
            folders,
            app_files,
            captures: log_dirs.iter().filter_map(|d| capture_folder(d)).collect(),
            docker,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.app_files.is_empty() && self.captures.is_empty() && self.docker.is_empty()
    }

    pub fn capture_count(&self) -> usize {
        self.captures.iter().map(|c| c.captures).sum()
    }

    /// One line per thing to remove, apart from the captures.
    pub fn describe(&self) -> Vec<String> {
        let mut out = vec![];
        for f in &self.app_files {
            out.push(f.display().to_string());
        }
        if let DockerLeftovers::Found {
            container,
            volume,
            images,
        } = &self.docker
        {
            if *container {
                out.push(format!("Docker container {}", crate::sandbox::CONTAINER));
            }
            if *volume {
                out.push(format!(
                    "Docker volume {} (sign-ins in the sandbox)",
                    crate::sandbox::HOME_VOLUME
                ));
            }
            for i in images {
                out.push(format!("Docker image {i}"));
            }
        }
        out
    }

    /// The same in a few words each, for a dialog, where long paths wrap badly.
    pub fn describe_short(&self) -> Vec<String> {
        let mut out = vec![];
        let name = |f: &PathBuf| f.file_name().map(|n| n.to_string_lossy().into_owned());
        for f in &self.app_files {
            let line = match name(f).as_deref() {
                Some("settings.json") => "Settings",
                Some(crate::mitm::CA_CERT_FILE | crate::mitm::CA_KEY_FILE) => {
                    "The sandbox certificate and its key"
                }
                Some("approved-compose") => "Approved compose configurations",
                _ => continue,
            };
            if !out.iter().any(|o| o == line) {
                out.push(line.to_string());
            }
        }
        match &self.docker {
            DockerLeftovers::Found {
                container,
                volume,
                images,
            } => {
                if *container {
                    out.push("The sandbox container".into());
                }
                if *volume {
                    out.push("The sandbox's home volume (sign-ins in the sandbox)".into());
                }
                if !images.is_empty() {
                    out.push(format!(
                        "{} (Docker)",
                        plural(images.len(), "sandbox image")
                    ));
                }
            }
            DockerLeftovers::NotRunning => {
                out.push("The Docker sandbox, if you used it (Docker is not running now)".into())
            }
            DockerLeftovers::NotInstalled => {}
        }
        out
    }

    /// The captures, as lines like "12 captures in C:\…\logs".
    pub fn describe_captures(&self) -> Vec<String> {
        self.captures
            .iter()
            .map(|c| format!("{} in {}", plural(c.captures, "capture"), c.dir.display()))
            .collect()
    }

    /// Remove everything found, and the captures if `captures`. Returns what failed.
    pub fn remove(&self, captures: bool) -> Vec<String> {
        let mut problems = crate::sandbox::remove_docker_leftovers(&self.docker);
        if self.docker == DockerLeftovers::NotRunning {
            problems.push(format!(
                "Docker is not running, so the sandbox could not be checked. If you used it, \
                 start Docker and run:\n{}",
                crate::sandbox::MANUAL_CLEANUP
            ));
        }
        let mut remove = |p: &Path| {
            let r = if p.is_dir() {
                std::fs::remove_dir_all(p)
            } else {
                std::fs::remove_file(p)
            };
            match r {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => problems.push(format!("{}: {e}", p.display())),
            }
        };
        for f in &self.app_files {
            remove(f);
        }
        problems.extend(crate::notify::unregister_app());
        if captures {
            problems.extend(self.remove_captures());
        }
        for d in &self.folders {
            let _ = std::fs::remove_dir(d);
        }
        problems
    }

    /// Remove only the captures. Returns what failed.
    pub fn remove_captures(&self) -> Vec<String> {
        let mut problems = vec![];
        for c in &self.captures {
            for f in &c.files {
                match std::fs::remove_file(f) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => problems.push(format!("{}: {e}", f.display())),
                }
            }
            // Gone only if nothing else is in it.
            let _ = std::fs::remove_dir(&c.dir);
        }
        problems
    }
}

/// The captures in `dir`, if there are any.
fn capture_folder(dir: &Path) -> Option<CaptureFolder> {
    let mut files = vec![];
    let mut captures = 0;
    for m in crate::capture::list_captures(dir) {
        captures += 1;
        files.extend(
            CAPTURE_PARTS
                .iter()
                .map(|p| dir.join(format!("{}{p}", m.base)))
                .filter(|f| f.exists()),
        );
    }
    let db = crate::usage_index::FILE;
    files.extend(
        ["", "-wal", "-shm", "-journal"]
            .iter()
            .map(|s| dir.join(format!("{db}{s}")))
            .filter(|f| f.exists()),
    );
    (!files.is_empty()).then(|| CaptureFolder {
        dir: dir.to_path_buf(),
        captures,
        files,
    })
}

fn is_app_folder(p: &Path) -> bool {
    p.file_name()
        .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("promptscope"))
}

fn same_dir(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

pub fn plural(n: usize, word: &str) -> String {
    if n == 1 {
        format!("1 {word}")
    } else {
        format!("{n} {word}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// %APPDATA%\PromptScope with config\settings.json, data\ (certificate, compose
    /// approvals, default captures) and a log folder of the user's with other files in it.
    fn setup(root: &Path) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
        let app = root.join("PromptScope");
        let settings = app.join("config").join("settings.json");
        let data = app.join("data");
        let logs = data.join("logs");
        let mine = root.join("my-logs");
        for d in [
            settings.parent().unwrap(),
            &logs,
            &mine,
            &data.join("approved-compose"),
        ] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(&settings, "{}").unwrap();
        std::fs::write(data.join("sandbox-ca.pem"), "cert").unwrap();
        std::fs::write(data.join("sandbox-ca.key"), "key").unwrap();
        std::fs::write(data.join("approved-compose").join("a.txt"), "x").unwrap();
        for (dir, base) in [(&logs, "one"), (&mine, "two"), (&mine, "three")] {
            let meta = crate::capture::Meta {
                base: base.into(),
                agent: "claude-code".into(),
                method: "POST".into(),
                url: "/v1/messages".into(),
                status: 200,
                duration_ms: 1,
                started_at: chrono::Utc::now(),
                format: crate::render::WireFormat::Anthropic,
                model: None,
                input_tokens: None,
                output_tokens: None,
                request_bytes: 0,
                request_headers: vec![],
                project: None,
                usage: None,
                account: None,
            };
            let json = serde_json::to_string(&meta).unwrap();
            std::fs::write(dir.join(format!("{base}.meta.json")), json).unwrap();
            for p in [".md", ".request.txt", ".response.txt"] {
                std::fs::write(dir.join(format!("{base}{p}")), "x").unwrap();
            }
        }
        std::fs::write(mine.join("usage.db"), "x").unwrap();
        std::fs::write(mine.join("notes.txt"), "the user's own file").unwrap();
        (settings, data, logs, mine)
    }

    #[test]
    fn keeps_captures_unless_asked() {
        let t = tempfile::tempdir().unwrap();
        let (settings, data, logs, mine) = setup(t.path());
        let l = Leftovers::find_in(
            Some(&settings),
            &data,
            &[logs.clone(), mine.clone()],
            DockerLeftovers::NotInstalled,
        );
        assert_eq!(l.app_files.len(), 4, "{:?}", l.app_files);
        assert_eq!(l.capture_count(), 3);
        assert_eq!(l.captures[1].files.len(), 9, "8 capture files and usage.db");
        assert!(l.remove(false).is_empty());
        assert!(!settings.exists() && !data.join("sandbox-ca.key").exists());
        assert!(!data.join("approved-compose").exists());
        assert!(logs.join("one.md").exists() && mine.join("two.meta.json").exists());
    }

    #[test]
    fn removes_captures_but_not_other_files() {
        let t = tempfile::tempdir().unwrap();
        let (settings, data, logs, mine) = setup(t.path());
        let l = Leftovers::find_in(
            Some(&settings),
            &data,
            &[logs, mine.clone()],
            DockerLeftovers::NotInstalled,
        );
        assert!(l.remove(true).is_empty());
        assert!(
            !t.path().join("PromptScope").exists(),
            "the app folder is gone"
        );
        let left: Vec<String> = std::fs::read_dir(&mine)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(left, ["notes.txt"]);
    }

    #[test]
    fn nothing_found_on_a_clean_machine() {
        let t = tempfile::tempdir().unwrap();
        let l = Leftovers::find_in(
            Some(&t.path().join("PromptScope/config/settings.json")),
            &t.path().join("PromptScope/data"),
            &[t.path().join("PromptScope/data/logs")],
            DockerLeftovers::NotInstalled,
        );
        assert!(l.is_empty());
        assert!(l.remove(true).is_empty());
    }

    #[test]
    fn docker_not_running_is_reported_with_the_commands() {
        let t = tempfile::tempdir().unwrap();
        let l = Leftovers::find_in(None, t.path(), &[], DockerLeftovers::NotRunning);
        let p = l.remove(false);
        assert_eq!(p.len(), 1);
        assert!(p[0].contains("docker volume rm promptscope-home"));
    }
}
