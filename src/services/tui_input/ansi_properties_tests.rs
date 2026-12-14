use proptest::prelude::*;
use proptest::test_runner::{RngSeed, TestRunner};

use super::ansi::strip_ansi_escape_sequences;

#[test]
fn ansi_capture_stripping_is_total_and_rendered_text_is_idempotent() {
    let scalar = prop_oneof![
        any::<char>(),
        Just('\x1b'),
        Just('\x07'),
        Just('\r'),
        Just('\n'),
        Just('['),
        Just(']'),
        Just('\\'),
        Just('한'),
        Just('🙂'),
    ];
    let cases = (
        proptest::collection::vec((0u8..4, scalar), 0..=64),
        prop_oneof![8 => Just(1usize), 1 => Just(32)],
    );
    TestRunner::new(ProptestConfig {
        cases: 128,
        rng_seed: RngSeed::Fixed(8803),
        failure_persistence: None,
        max_shrink_iters: 128,
        ..Default::default()
    })
    .run(&cases, |(sample, copies)| {
        let mut styled = "\x1b[2m한글🙂\x1b[0m\r\n".to_owned();
        let mut expected = "한글🙂\n".to_owned();
        let mut mixed = String::new();
        for (style, scalar) in sample {
            let (open, close) = [
                ("", ""),
                ("\x1b[38;5;22m", "\x1b[0m"),
                ("\x1b]8;;about:blank\x07", "\x1b]8;;\x07"),
                ("\x1b]8;;about:blank\x1b\\", "\x1b]8;;\x1b\\"),
            ][usize::from(style)];
            mixed.push_str(open);
            mixed.push(scalar);
            mixed.push_str(close);
            let visible = if scalar == '\x1b' { '␛' } else { scalar };
            styled.push_str(open);
            styled.push(visible);
            styled.push_str(close);
            if visible != '\r' {
                expected.push(visible);
            }
        }
        let rendered = strip_ansi_escape_sequences(&styled.repeat(copies));
        prop_assert_eq!(&rendered, &expected.repeat(copies));
        prop_assert_eq!(strip_ansi_escape_sequences(&rendered), rendered);

        let mixed = mixed.repeat(copies);
        for partial in ["\x1b[12;", "\x1b]8;;about:blank", "\x1b"] {
            let capture = format!("{mixed}{partial}");
            let plain = strip_ansi_escape_sequences(&capture);
            prop_assert_eq!(&plain, &strip_ansi_escape_sequences(&capture));
            prop_assert!(!plain.contains('\r'));
            let mut original = capture.chars();
            prop_assert!(
                plain
                    .chars()
                    .all(|character| original.by_ref().any(|seen| seen == character))
            );
        }
        Ok(())
    })
    .unwrap_or_else(|error| panic!("seed=8803 {error}"));
}
