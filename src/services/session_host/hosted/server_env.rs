use std::path::Path;
pub(crate) fn server_env(home: &Path) -> Vec<(String, String)> {
    let mut env = vec![
        ("HOME".to_owned(), home.display().to_string()),
        (
            "PATH".to_owned(),
            "/usr/bin:/bin:/usr/sbin:/sbin".to_owned(),
        ),
        ("TERM".to_owned(), "xterm-256color".to_owned()),
    ];
    if let Some((user, shell)) = crate::utils::home_path::effective_login() {
        env.push(("USER".to_owned(), user.clone()));
        env.push(("LOGNAME".to_owned(), user));
        env.push(("SHELL".to_owned(), shell));
    }
    for key in ["TMPDIR", "LANG", "LC_ALL"] {
        if let Ok(value) = std::env::var(key) {
            env.push((key.to_owned(), value));
        }
    }
    if let Ok(agent) = std::env::var("SSH_AUTH_SOCK") {
        use std::os::unix::fs::FileTypeExt;
        if std::fs::metadata(&agent).is_ok_and(|meta| meta.file_type().is_socket()) {
            env.push(("SSH_AUTH_SOCK".to_owned(), agent));
        }
    }
    env
}
