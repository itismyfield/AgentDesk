use std::path::PathBuf;

pub fn declared(config: &super::Config) -> impl Iterator<Item = (&str, PathBuf)> {
    let entries = config
        .providers
        .get("claude")
        .map(|claude| &claude.transcript_homes);
    entries.into_iter().flatten().map(|entry| {
        let home = PathBuf::from(crate::utils::format::expand_tilde_string(entry));
        (entry.as_str(), home)
    })
}

pub(crate) fn warn_unusable_transcript_homes(config: &super::Config) {
    for (entry, home) in declared(config) {
        let problem = match () {
            _ if !home.is_absolute() => "not an absolute path",
            _ if !home.is_dir() => "not an existing directory",
            _ => continue,
        };
        tracing::warn!(
            "providers.claude.transcript_homes entry {entry:?} is {problem}; /resume ignores it"
        );
    }
}
