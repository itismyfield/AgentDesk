key: 691-stale-turn-release
| `stale-turn-release` Herdr stale turn and V2 admission receipt cap (#8905) | `d2123a75c2` | Legacy host refusal kept a verified stale turn held, and overflow could evict a receipt still in use. Both cases are RED. | Four scoped configs verify stale release, replacement and custody. [Transitions and results](stale-turn-release/stale-turn-release.report.md) |
