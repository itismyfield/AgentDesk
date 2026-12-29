use crate::services::tui_prompt_dedupe::binding_events;

pub struct BindingRoot(Option<std::path::PathBuf>);
impl BindingRoot {
    pub fn enter(root: Option<&std::path::Path>) -> Self {
        let previous = binding_events::test_root();
        binding_events::set_test_root(root);
        Self(previous)
    }
}
impl Drop for BindingRoot {
    fn drop(&mut self) {
        binding_events::set_test_root(self.0.as_deref());
    }
}
