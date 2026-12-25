use std::{fs, io, ops::Range, path::Path, sync::LazyLock};

#[derive(serde::Deserialize)]
pub struct Format {
    heading: String,
    end: String,
    close: String,
    pub questions: [[String; 5]; 5],
}

pub static FORMAT: LazyLock<Format> = LazyLock::new(|| {
    let format = include_str!("../../../dashboard/src/components/onboarding/secretaryAnswers.json");
    serde_json::from_str(format).expect("secretary answer format")
});

pub fn render(answers: &[String; 5]) -> String {
    let lines: String = (FORMAT.questions.iter().zip(answers))
        .filter(|(_, answer)| !answer.trim().is_empty())
        .map(|([open, ..], answer)| format!("{open}{answer}{}\n", FORMAT.close))
        .collect();
    if lines.is_empty() {
        return lines;
    }
    format!("\n\n{}\n{lines}{}", FORMAT.heading, FORMAT.end)
}

pub fn read(prompt: &str) -> Option<(Range<usize>, [String; 5])> {
    let heading = &FORMAT.heading;
    let Some(from) = prompt.find(&format!("\n\n{heading}\n")) else {
        let end = prompt.len();
        return (!prompt.contains(heading)).then(|| (end..end, Default::default()));
    };
    let to = from + prompt[from..].find(&FORMAT.end)? + FORMAT.end.len();
    let section = &prompt[from..to];
    let answers = FORMAT.questions.each_ref().map(|[open, ..]| {
        let mut lines = section.lines().filter_map(|line| line.strip_prefix(open));
        let answer = lines.find_map(|line| line.strip_suffix(&FORMAT.close));
        answer.unwrap_or_default().to_owned()
    });
    let readable = render(&answers) == section && !prompt[to..].contains(heading);
    readable.then_some((from..to, answers))
}

pub fn save(path: &Path, prompt: &str) -> Result<(), String> {
    let failed = |error: io::Error| format!("role prompt {}: {error}", path.display());
    let Some((_, answers)) = read(prompt) else {
        return Ok(());
    };
    let section = render(&answers);
    let next = match fs::read_to_string(path) {
        Ok(saved) => match read(&saved) {
            Some((old, _)) => [&saved[..old.start], &section, &saved[old.end..]].concat(),
            None => return Ok(()),
        },
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(failed(error)),
        Err(_) if section.is_empty() => return Ok(()),
        Err(_) => prompt.to_owned(),
    };
    fs::create_dir_all(path.parent().unwrap_or(path)).map_err(failed)?;
    fs::write(path, next).map_err(failed)
}
