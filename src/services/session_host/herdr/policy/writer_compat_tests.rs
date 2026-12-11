use super::upsert;

mod pinned {
    include!(concat!(
        env!("ADK_REPO_ROOT"),
        "/tests/fixtures/herdr_writer/upstream_functions.rs"
    ));

    pub(super) fn section(content: &str, section: &str, key: &str, value: &str) -> String {
        upsert_section_raw(content, section, key, value)
    }
}

#[test]
fn pinned_writer_golden_cases_cover_insert_replace_and_noncanonical_headers() {
    for raw in [
        "",
        "[session]\nresume_agents_on_restore=true # old\n",
        "[theme]\nname='dark'\n",
        "[session] # comment\nresume_agents_on_restore=true\n",
    ] {
        assert_eq!(
            upsert(raw, "session", "resume_agents_on_restore", "false"),
            pinned::section(raw, "session", "resume_agents_on_restore", "false"),
            "pinned_writer_exactness_contract"
        );
    }
}
