use super::*;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Delivery {
    pub channel: u64,
    pub primary: u64,
    pub execution: String,
    pub evidence: String,
    pub messages: BTreeSet<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct PendingDelivery {
    pub(super) delivery: Delivery,
    received: bool,
    pending: BTreeSet<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeliveryEvent {
    Import(Delivery),
    Receipt(Delivery),
    Ack(Delivery, u64),
}

impl State {
    pub(super) fn delivery_event(
        &mut self,
        channel: u64,
        event: DeliveryEvent,
    ) -> Result<bool, Refusal> {
        let delivery = match &event {
            DeliveryEvent::Import(d) | DeliveryEvent::Receipt(d) | DeliveryEvent::Ack(d, _) => d,
        };
        if delivery.channel != channel
            || delivery.primary == 0
            || delivery.execution.is_empty()
            || delivery.evidence.is_empty()
            || delivery.messages.contains(&0)
        {
            return Err(Refusal::EffectMismatch);
        }
        let key = delivery.primary;
        if let Some(old) = self.deliveries.get(&key) {
            if old.delivery != *delivery {
                return Err(Refusal::EffectMismatch);
            }
        } else if matches!(event, DeliveryEvent::Import(_)) {
            self.deliveries.insert(
                key,
                PendingDelivery {
                    delivery: delivery.clone(),
                    received: false,
                    pending: delivery.messages.clone(),
                },
            );
            return Ok(true);
        } else {
            return Err(Refusal::EffectMismatch);
        }
        let debt = self
            .deliveries
            .get_mut(&key)
            .ok_or(Refusal::EffectMismatch)?;
        let changed = match event {
            DeliveryEvent::Import(_) => false,
            DeliveryEvent::Receipt(_) => !std::mem::replace(&mut debt.received, true),
            DeliveryEvent::Ack(_, id) if debt.received && debt.delivery.messages.contains(&id) => {
                debt.pending.remove(&id)
            }
            _ => return Err(Refusal::EffectMismatch),
        };
        if debt.received && debt.pending.is_empty() {
            self.deliveries.remove(&key);
        }
        Ok(changed)
    }
}

impl ChannelStore {
    pub async fn delivery_event(&mut self, event: DeliveryEvent) -> Result<(), StoreError> {
        self.commit_event(SettlementEvent::Delivery(event))
            .await
            .map(|_| ())
    }

    pub fn has_pending_reactions(&self) -> bool {
        self.settlement()
            .committed
            .deliveries
            .values()
            .any(|d| d.received && !d.pending.is_empty())
    }

    pub fn pending_reactions(&self) -> Vec<(Delivery, u64)> {
        self.settlement()
            .committed
            .deliveries
            .values()
            .filter(|d| d.received)
            .flat_map(|d| d.pending.iter().map(move |id| (d.delivery.clone(), *id)))
            .collect()
    }
}
