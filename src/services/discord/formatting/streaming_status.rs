use super::*;

pub fn floor_char_boundary(s: &str, index: usize) -> usize {
    if index >= s.len() {
        s.len()
    } else {
        let mut i = index;
        while !s.is_char_boundary(i) {
            i -= 1;
        }
        i
    }
}

#[cfg(test)]
pub(super) fn char_count(s: &str) -> usize {
    s.chars().count()
}

pub fn build_processing_status_block(indicator: &str) -> String {
    format!("{indicator} 계속 처리 중")
}
