pub mod scan;

macro_rules! evidence_enum {
    ($(#[$meta:meta])* $name:ident { $($variant:ident),* $(,)? }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
        pub enum $name {
            $($variant,)*
            #[default]
            Unknown,
        }
    };
}

evidence_enum!(Parse { Strict, Malformed });
evidence_enum!(Suffix {
    Quiet,
    Prompt,
    Output,
    Start,
    Partial,
    Unrecognized
});
evidence_enum!(Closed { Own, Open });
