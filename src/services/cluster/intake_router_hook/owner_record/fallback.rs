pub(crate) mod notice;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Availability {
    Available,
    Unavailable,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Held {
    NoGateway,
    HomeUnknown,
    HomeConflict,
    StorageUnknown,
    InvalidPair,
    AvailabilityUnknown,
    NeitherAvailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target<'a> {
    Selected(&'a str),
    Held(Held),
}

impl Availability {
    pub(super) fn is_available(self) -> bool {
        self == Self::Available
    }
}

pub(super) fn choose_target<'a>(
    home: Option<&str>,
    conflict: bool,
    pair: &'a [String; 2],
    availability: [Availability; 2],
) -> Target<'a> {
    if conflict {
        return Target::Held(Held::HomeConflict);
    }
    let Some(home) = home else {
        return Target::Held(Held::HomeUnknown);
    };
    let [a, b] = pair;
    if a.trim().is_empty() || b.trim().is_empty() || a == b {
        return Target::Held(Held::InvalidPair);
    }
    let Some(index) = pair.iter().position(|node| node == home) else {
        return Target::Held(Held::HomeUnknown);
    };
    match (availability[index], availability[1 - index]) {
        (Availability::Available, _) => Target::Selected(&pair[index]),
        (Availability::Unavailable, Availability::Available) => Target::Selected(&pair[1 - index]),
        (Availability::Unavailable, Availability::Unavailable) => {
            Target::Held(Held::NeitherAvailable)
        }
        _ => Target::Held(Held::AvailabilityUnknown),
    }
}
