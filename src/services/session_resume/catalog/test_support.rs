use super::*;
use filetime::{FileTime, set_file_mtime};

pub struct Fixture {
    pub root: tempfile::TempDir,
    pub home: PathBuf,
    pub current: PathBuf,
    pub sibling: PathBuf,
}
impl Fixture {
    pub fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let current = root.path().join("claude-adk-cc-20260101-000001");
        let sibling = root.path().join("claude-adk-cc-20260101-000002");
        fs::create_dir_all(&current).unwrap();
        fs::create_dir_all(&sibling).unwrap();
        Self {
            root,
            home,
            current,
            sibling,
        }
    }
    pub fn transcript(&self, cwd: &Path, id: &str, contents: &str, mtime: i64) -> PathBuf {
        self.transcript_in(&self.home, cwd, id, contents, mtime)
    }
    pub fn transcript_in(
        &self,
        home: &Path,
        cwd: &Path,
        id: &str,
        contents: &str,
        mtime: i64,
    ) -> PathBuf {
        let dir = claude_project_dir_candidates_for_cwd(cwd, Some(home))
            .unwrap()
            .remove(0);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{id}.jsonl"));
        fs::write(&path, contents).unwrap();
        set_file_mtime(&path, FileTime::from_unix_time(mtime, 0)).unwrap();
        path
    }
    pub fn choices(
        &self,
        current: Option<&str>,
        live: &HashSet<String>,
        partial: &str,
    ) -> Vec<ResumeChoice> {
        choices(
            self.current.to_str().unwrap(),
            current,
            live,
            Some(&self.home),
            &[],
            partial,
            Instant::now() + Duration::from_secs(2),
        )
    }
}
