#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Piece<'a> {
    Text(char),
    Csi { params: &'a str, end: char },
}

pub(crate) fn pieces(capture: &str) -> Pieces<'_> {
    Pieces { rest: capture }
}

pub(crate) struct Pieces<'a> {
    rest: &'a str,
}

impl<'a> Iterator for Pieces<'a> {
    type Item = Piece<'a>;

    fn next(&mut self) -> Option<Piece<'a>> {
        loop {
            let mut chars = self.rest.chars();
            let c = chars.next()?;
            let after = chars.as_str();
            if c == '\x1b' {
                if let Some(body) = after.strip_prefix('[') {
                    let Some(at) = body.find(|c| ('@'..='~').contains(&c)) else {
                        self.rest = "";
                        return None;
                    };
                    self.rest = &body[at + 1..];
                    let end = char::from(body.as_bytes()[at]);
                    return Some(Piece::Csi {
                        params: &body[..at],
                        end,
                    });
                }
                if let Some(rest) = after.strip_prefix(']').and_then(after_osc) {
                    self.rest = rest;
                    continue;
                }
            }
            self.rest = after;
            return Some(Piece::Text(c));
        }
    }
}

fn after_osc(body: &str) -> Option<&str> {
    let rest = &body[body.find(['\x07', '\x1b', '\n'])?..];
    rest.strip_prefix('\x07')
        .or_else(|| rest.strip_prefix("\x1b\\"))
}

pub fn strip_ansi_escape_sequences(capture: &str) -> String {
    pieces(capture)
        .filter_map(|piece| match piece {
            Piece::Text(c) if c != '\r' => Some(c),
            _ => None,
        })
        .collect()
}
