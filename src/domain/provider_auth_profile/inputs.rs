#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProfileOverrides<'a> {
    pub channel: Option<&'a str>,
    pub agent: Option<&'a str>,
}

impl<'a> ProfileOverrides<'a> {
    pub fn new(channel: Option<&'a str>, agent: Option<&'a str>) -> Self {
        let normalize =
            |value: Option<&'a str>| value.map(str::trim).filter(|value| !value.is_empty());
        Self {
            channel: normalize(channel),
            agent: normalize(agent),
        }
    }
}
