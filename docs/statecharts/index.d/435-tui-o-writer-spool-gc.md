key: 435-tui-o-writer-spool-gc
| `tui-o-writer` 끝난 세션 출력 사본 정리 (#10217) | `5a2f526335` → `de35e411af` | 열린 턴 사본을 영구 보유하거나, 시작 행 회수 뒤 늦은 오류가 게시되지 않음 | `WriterSpoolGc` 11cfg: After GREEN, 기대 RED 10. 원본이 남으면 검증 재독·1회 게시, 소실 시 해당 행만 건너뛴다. [차트](tui-o-writer/spool-gc.chart.mmd) · [보고서](tui-o-writer/spool-gc.report.md) |
