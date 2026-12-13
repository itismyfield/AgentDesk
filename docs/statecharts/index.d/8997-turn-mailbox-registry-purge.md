key: 8997-turn-mailbox-registry-purge
| Turn mailbox registry purge (#8997) | fbc47de609 | A new input can resolve the closed actor between the idle verdict and unlink. | RegistryPurge checks that the atomic transition preserves live registration and admits a racing input. [Report](turn-mailbox/registry-purge.report.md) |
