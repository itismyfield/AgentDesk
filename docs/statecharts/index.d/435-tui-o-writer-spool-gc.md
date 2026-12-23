key: 435-tui-o-writer-spool-gc
| `tui-o-writer` 끝난 세션 출력 사본 정리 (#10217) | `2c2b2332da` → `234f7cfdd3` | Before: 끝난 원본마다 한 조각이 남아 상한을 채우고, 문장 중간에는 아무것도 비우지 못해 `EndedSpoolFreed`·`SentenceContinues` 위반 | `WriterSpoolGc` 10cfg: `After` GREEN, 기대 RED 9. 미게시 조각·열린 턴·보류된 알림·부모·증명 없는 갈래는 남긴다. [보고서](tui-o-writer/spool-gc.report.md) |
