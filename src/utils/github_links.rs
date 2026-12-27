fn github_path(raw: &str) -> Option<(String, Vec<&str>)> {
    let trimmed = raw.trim().trim_end_matches(".git").trim_matches('/');
    let path = if let Some(path) = trimmed
        .strip_prefix("git@github.com:")
        .or_else(|| trimmed.strip_prefix("ssh://git@github.com/"))
    {
        path
    } else if trimmed.starts_with("https://github.com/")
        || trimmed.starts_with("http://github.com/")
    {
        trimmed.rsplit_once("github.com/")?.1
    } else {
        trimmed
    };

    let segments: Vec<_> = path
        .split('/')
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
        .collect();
    let owner = *segments.first()?;
    let repo = segments.get(1)?.trim_end_matches(".git");
    if !valid_github_owner_or_repo_segment(owner) || !valid_github_owner_or_repo_segment(repo) {
        return None;
    }
    Some((format!("{owner}/{repo}"), segments))
}

fn valid_github_owner_or_repo_segment(segment: &str) -> bool {
    !segment.is_empty()
        && !segment.contains(':')
        && !segment.chars().any(char::is_whitespace)
        && segment != "."
        && segment != ".."
}

pub fn normalize_github_repo_id(raw: &str) -> Option<String> {
    github_path(raw).map(|(repo, _)| repo)
}

pub fn normalize_github_issue_url(raw: &str) -> Option<String> {
    let (repo_id, segments) = github_path(raw)?;
    let issue_number = segments.windows(2).find_map(|window| {
        if window[0] != "issues" {
            return None;
        }
        let issue_number = window[1].parse::<i64>().ok()?;
        (issue_number > 0).then_some(issue_number)
    })?;
    Some(format!(
        "https://github.com/{repo_id}/issues/{issue_number}"
    ))
}

pub fn pull_request(url: &str, repo: &str) -> Option<(String, i64)> {
    let (found, segments) = github_path(url)?;
    let same = found.eq_ignore_ascii_case(repo);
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
