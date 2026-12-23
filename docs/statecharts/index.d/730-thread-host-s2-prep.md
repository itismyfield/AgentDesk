key: 730-thread-host-s2-prep
| thread-host S2 placement contract (#8118; T3) | 23f0f1a812 + T3 | MutS2NoBootResolve and MutS2NoPermit break strict first-input progress; S2Replay keeps settlement distinct from submission | W2 covers live NewThread, RetryNew and DispatchNew cells; an unconfigured parent or failed lookup cannot launch a managed input. [Report](thread-host/thread-host-t3.report.md) |
