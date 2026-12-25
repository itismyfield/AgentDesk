pub(crate) fn execute<A, S>(
    actions: &[A],
    mut step: impl FnMut(&A) -> Result<usize, S>,
    after: impl Fn(&A, Option<&A>, usize) -> Result<(), S>,
) -> Result<(), S> {
    for (index, action) in actions.iter().enumerate() {
        let confirmed = step(action)?;
        after(action, actions.get(index + 1), confirmed)?;
    }
    Ok(())
}
