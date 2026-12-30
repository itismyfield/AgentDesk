# iMessage input admission (#12528)

The opt-in [channel](../design/i12528-imessage-channel.design.md) uses the original GUID and destination to recover the same ticket. The owner confirms the queued input before launch. While a turn runs, Discord inputs follow the existing person policy. After checking for surviving turns and relay activity, the idle handoff promotes the first waiting iMessage and releases the old grant. A missing cancellation token alone cannot establish that the channel is idle. Each such input starts alone. A running iMessage also excludes joins. See the [state chart](../statecharts/i12528/Imessage.chart.mmd).

The ticket identity comes from `imessage_identity` in
[origin.rs](../../src/services/chat/queue/input_owner/origin.rs).
Follow `prefer_idle_imessage` in
[drive.rs](../../src/services/chat/queue/input_owner/drive.rs) for the idle handoff.
