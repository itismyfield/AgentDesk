#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, clap::ValueEnum)]
pub(crate) enum ChannelKind {
    #[default]
    Text,
    Forum,
}
