fn github_path_segments(raw: &str) -> Option<Vec<&str>> {
    let trimmed = raw.trim().trim_end_matches(".git").trim_matches('/');
    if trimmed.is_empty() {
        return None;
    }

    let path = if let Some(path) = trimmed.strip_prefix("git@github.com:") {
        path
    } else if let Some(path) = trimmed.strip_prefix("ssh://git@github.com/") {
        path
    } else if trimmed.starts_with("https://github.com/")
        || trimmed.starts_with("http://github.com/")
    {
        let index = trimmed.rfind("github.com/")?;
        &trimmed[index + "github.com/".len()..]
    } else {
        trimmed
    };

    let segments = path
        .trim_matches('/')
        .split('/')
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>();
    (!segments.is_empty()).then_some(segments)
}

fn valid_github_owner_or_repo_segment(segment: &str) -> bool {
    !segment.is_empty()
        && !segment.contains(':')
        && !segment.chars().any(char::is_whitespace)
        && segment != "."
        && segment != ".."
}

pub fn normalize_github_repo_id(raw: &str) -> Option<String> {
    let segments = github_path_segments(raw)?;
    let owner = segments.first()?.trim();
    let repo = segments.get(1)?.trim().trim_end_matches(".git");
    if !valid_github_owner_or_repo_segment(owner) || !valid_github_owner_or_repo_segment(repo) {
        return None;
    }
    Some(format!("{owner}/{repo}"))
}

fn issue_number_from_segments(segments: &[&str]) -> Option<i64> {
    segments.windows(2).find_map(|window| {
        if window[0] != "issues" {
            return None;
        }
        let issue_number = window[1].parse::<i64>().ok()?;
        (issue_number > 0).then_some(issue_number)
    })
}

pub fn normalize_github_issue_url(raw: &str) -> Option<String> {
    let segments = github_path_segments(raw)?;
    let repo_id = normalize_github_repo_id(raw)?;
    let issue_number = issue_number_from_segments(&segments)?;
    Some(format!(
        "https://github.com/{repo_id}/issues/{issue_number}"
    ))
}

pub fn pull_request(url: &str, repo: &str) -> Option<(String, i64)> {
    let segments = github_path_segments(url)?;
    let same = normalize_github_repo_id(url)?.eq_ignore_ascii_case(repo);
    let ["pull", number] = segments.get(2..4)? else {
        return None;
    };
    let number = number.parse().ok().filter(|_| same)?;
    let url = format!("https://github.com/{repo}/pull/{number}");
    Some((url, number))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_github_repo_id_accepts_repo_and_url_forms() {
        assert_eq!(
            normalize_github_repo_id("itismyfield/AgentDesk").as_deref(),
            Some("itismyfield/AgentDesk")
        );
        assert_eq!(
            normalize_github_repo_id("https://github.com/itismyfield/AgentDesk/issues/1929")
                .as_deref(),
            Some("itismyfield/AgentDesk")
        );
        assert_eq!(
            normalize_github_repo_id("git@github.com:itismyfield/AgentDesk.git").as_deref(),
            Some("itismyfield/AgentDesk")
        );
    }

    #[test]
    fn normalize_github_issue_url_repairs_duplicated_github_prefix() {
        assert_eq!(
            normalize_github_issue_url(
                "https://github.com/https://github.com/itismyfield/AgentDesk/issues/1830/issues/1830",
            )
            .as_deref(),
            Some("https://github.com/itismyfield/AgentDesk/issues/1830")
        );
    }
}
