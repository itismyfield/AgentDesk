use std::num::NonZeroU64;

use proptest::prelude::*;
use proptest::test_runner::{RngSeed, TestRunner};
use uuid::Uuid;

use crate::domain::message_split::DISCORD_MSG_LIMIT;
use crate::services::tui_o::store::agy_delivery::TurnKey;

use super::plan::{Plan, Seal, Terminal, hash};

fn derive(body: &str) -> Plan {
    let nonce = Uuid::from_u128(1);
    let id = NonZeroU64::new(7).unwrap();
    Plan::derive(
        Seal {
            key: TurnKey {
                destination: id,
                id,
                nonce,
            },
            last_seq: 1,
            terminal: Terminal::Done {
                conversation: nonce,
                body: body.into(),
                sha256: hash(body),
                split_version: 1,
            },
        },
        None,
    )
    .unwrap()
}

fn without_display_fences<'a>(payload: &'a str, source: &str) -> Option<&'a str> {
    [Some(payload), payload.strip_suffix("\n```")]
        .into_iter()
        .flatten()
        .find_map(|candidate| {
            let offset = candidate.len().checked_sub(source.len())?;
            let (prefix, original) = candidate.split_at_checked(offset)?;
            let reopen = prefix
                .strip_prefix("```")
                .and_then(|value| value.strip_suffix('\n'))
                .is_some_and(|language| {
                    !language.contains('\n')
                        && language.encode_utf16().count() <= DISCORD_MSG_LIMIT / 4
                });
            (original == source && (prefix.is_empty() || reopen)).then_some(original)
        })
}

#[test]
fn o_writer_chunks_keep_utf8_ranges_and_every_original_byte() {
    let scalar = prop_oneof![
        any::<char>(),
        Just('한'),
        Just('🙂'),
        Just('\n'),
        Just('\r'),
        Just('\t'),
        Just('\0'),
        Just('`'),
        Just('。'),
    ];
    let cases = (
        proptest::collection::vec(scalar, 0..=22),
        1976usize..=2024,
        1usize..=64,
        prop_oneof![Just(None), (0usize..=525).prop_map(Some)],
    );
    TestRunner::new(ProptestConfig {
        cases: 128,
        rng_seed: RngSeed::Fixed(8803),
        failure_persistence: None,
        max_shrink_iters: 128,
        ..Default::default()
    })
    .run(&cases, |(scalars, width, repeats, language)| {
        let line = format!("{}\u{301}한글🙂\n", scalars.into_iter().collect::<String>());
        let long = format!("{}한🙂", "가".repeat(width));
        let middle = format!("{long}\n{}", line.repeat(repeats));
        let body = match language {
            Some(length) => format!("\n```rust{}\n{middle}\n```\n끝🙂\n ", "λ".repeat(length)),
            None => format!("\n{middle}\n끝🙂\n "),
        };
        let plan = derive(&body);
        prop_assert!(plan.body.len() >= 2);
        prop_assert_eq!(&plan, &derive(&body));
        let mut end = 0;
        let mut restored = String::new();
        for piece in &plan.body {
            prop_assert_eq!(piece.source.start, end);
            prop_assert!(piece.source.end > end);
            prop_assert!(piece.payload.encode_utf16().count() <= DISCORD_MSG_LIMIT);
            let source = body
                .get(piece.source.clone())
                .ok_or_else(|| TestCaseError::fail("source range crosses a UTF-8 boundary"))?;
            let original = without_display_fences(&piece.payload, source).ok_or_else(|| {
                TestCaseError::fail("delivery changed bytes outside display fence repair")
            })?;
            restored.push_str(original);
            end = piece.source.end;
        }
        prop_assert_eq!(end, body.len());
        prop_assert_eq!(restored, body);
        Ok(())
    })
    .unwrap_or_else(|error| panic!("seed=8803 {error}"));
}
