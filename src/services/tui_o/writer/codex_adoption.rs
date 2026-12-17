//! A strict read of a Codex rollout, as the first activation judges a source it has not bound yet.
//! Nothing here reads runtime state or writes a store.

pub mod scan;

macro_rules! evidence_enum {
    ($(#[$meta:meta])* $name:ident { $($variant:ident),* $(,)? }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
        pub enum $name {
            $($variant,)*
            /// Not stated, or stated in a form this reader does not know.
            #[default]
            Unknown,
        }
    };
}

evidence_enum!(Parse { Strict, Malformed });
evidence_enum!(
    /// `Unrecognized`: a record outside the allowed non-output list; `Partial`: a cut line or a
    /// cursor off a record end.
    Suffix {
        Quiet,
        Prompt,
        Output,
        Start,
        Partial,
        Unrecognized
    }
);
evidence_enum!(
    /// `Own`: the last turn ended by its own completion with nothing open after it.
    Closed { Own, Open }
);
