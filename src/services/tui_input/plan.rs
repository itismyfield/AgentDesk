pub(crate) trait PlanStep<A> {
    type Stop;
    type Outcome;
    fn step(&mut self, action: &A) -> Result<(), Self::Stop>;
    fn confirmed(&self) -> usize;
    fn finish(self, stop: Option<Self::Stop>) -> Self::Outcome;
}

pub(crate) fn execute<A, P: PlanStep<A>>(
    mut plan: P,
    actions: &[A],
    after: impl Fn(&A, Option<&A>, usize) -> Result<(), P::Stop>,
) -> P::Outcome {
    for (index, action) in actions.iter().enumerate() {
        if let Err(stop) = plan
            .step(action)
            .and_then(|()| after(action, actions.get(index + 1), plan.confirmed()))
        {
            return plan.finish(Some(stop));
        }
    }
    plan.finish(None)
}
