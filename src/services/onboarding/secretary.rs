use std::{fs, io, ops::Range, path::Path, sync::LazyLock};

const HEADING: &str = "## 비서 응대 설정";
const END: &str = "<!-- 비서 응대 설정 끝 -->";
const CLOSE: &str = "”입니다.";

pub static QUESTIONS: LazyLock<[[String; 5]; 5]> = LazyLock::new(|| {
    let questions =
        include_str!("../../../dashboard/src/components/onboarding/secretaryAnswers.json");
    serde_json::from_str(questions).expect("secretary questions")
});

pub fn render(answers: &[String; 5]) -> String {
    let lines: String = (QUESTIONS.iter().zip(answers))
        .filter(|(_, answer)| !answer.trim().is_empty())
        .map(|([open, ..], answer)| format!("{open}{answer}{CLOSE}\n"))
        .collect();
    if lines.is_empty() {
        return lines;
    }
    format!("\n\n{HEADING}\n{lines}{END}")
}

pub fn read(prompt: &str) -> Option<(Range<usize>, [String; 5])> {
    let Some(from) = prompt.find(&format!("\n\n{HEADING}\n")) else {
        let end = prompt.len();
        return (!prompt.contains(HEADING)).then(|| (end..end, Default::default()));
    };
    let to = from + prompt[from..].find(END)? + END.len();
    let section = &prompt[from..to];
    let answers = QUESTIONS.each_ref().map(|[open, ..]| {
        let mut lines = section.lines().filter_map(|line| line.strip_prefix(open));
        let answer = lines.find_map(|line| line.strip_suffix(CLOSE));
        answer.unwrap_or_default().to_owned()
    });
    let readable = render(&answers) == section && !prompt[to..].contains(HEADING);
    readable.then_some((from..to, answers))
}

pub fn save(path: &Path, base: &str, changes: &[Option<String>]) -> Result<(), String> {
    let failed = |error: io::Error| format!("role prompt {}: {error}", path.display());
    let (saved, exists) = match fs::read_to_string(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => (base.to_owned(), false),
        saved => (saved.map_err(failed)?, true),
    };
    let mut next = saved.clone();
    if let Some((old, mut answers)) = read(&saved) {
        for (answer, change) in answers.iter_mut().zip(changes) {
            if let Some(change) = change {
                answer.clone_from(change);
            }
        }
        next.replace_range(old, &render(&answers));
    }
    if next == saved && (exists || saved.trim().is_empty()) {
        return Ok(());
    }
    let parent = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent).map_err(failed)?;
    if exists {
        return fs::write(path, next).map_err(failed);
    }
    let mut file = tempfile::NamedTempFile::new_in(parent).map_err(failed)?;
    io::Write::write_all(&mut file, next.as_bytes()).map_err(failed)?;
    file.persist_noclobber(path)
        .map(drop)
        .map_err(|error| failed(error.error))
}
