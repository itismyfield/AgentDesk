# Reserved thread launch

At `84678bfa2d` a thread could start before its pane was registered. If no
rehydration pass runs, the hook cannot verify the launch source. Both
`Before` and `MutNoEarly` exercise that loss of progress through `BodyPosted`.

`After` registers the pane before the first input. Given eventual verification,
writer adoption and end of turn, the thread writer posts the body from the
verified source. The next input can start once the turn ends, independent of
body publication. `OnePost` constrains the body state and `WriterPost` only
accepts an unposted body. This model abstracts transport failures and retries.
