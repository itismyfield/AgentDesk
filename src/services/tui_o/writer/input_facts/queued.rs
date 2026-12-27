use super::native::{QueueRecord as Record, classify, dequeue_target};
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Waiting,
    Dequeued,
    Attached,
    Running,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Input {
    exact: bool,
    body: Option<String>,
    stage: Stage,
    command: bool,
    absorbed: bool,
}

impl Input {
    fn holds(&self, body: &str) -> bool {
        self.body.as_deref().map(str::trim) == Some(body)
    }

    fn new(body: Option<String>, stage: Stage) -> Self {
        Self {
            exact: false,
            body,
            stage,
            command: false,
            absorbed: false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct QueuedInputs {
    dequeue: Option<(u64, usize)>,
    inputs: Vec<Input>,
    removed: usize,
}

impl super::InputFacts {
    pub fn compact_end(&self, from: u64) -> Option<&'static str> {
        let closed = self.last_closed_range.map(|((start, _), _)| start) >= Some(from);
        match self.last_close_aborted {
            _ if self.compacted >= Some(from) && (closed || self.local) => Some("압축을 마쳤어요."),
            _ if !closed => None,
            Some(true) => Some("압축이 취소됐어요."),
            _ => Some("압축하지 못했어요."),
        }
    }
}

impl QueuedInputs {
    pub(super) fn owed(&self) -> usize {
        let waiting = self
            .inputs
            .iter()
            .filter(|input| input.stage != Stage::Running);
        waiting.count()
    }

    pub(super) fn read(
        &mut self,
        value: &Value,
        open: bool,
        opened: bool,
        range: (u64, u64),
        dequeue_text: impl FnOnce(&Value) -> Option<String>,
    ) {
        let prior = self.dequeue.take().filter(|(end, _)| *end == range.0);
        let record = classify(value);
        match record {
            Some(Record::Enqueue(body)) => {
                let exact = dequeue_text(value);
                self.inputs.push(Input {
                    exact: exact.is_some(),
                    ..Input::new(exact.or(body), Stage::Waiting)
                });
            }
            Some(Record::Withdraw(body)) => {
                self.removed += 1;
                self.withdraw(&body);
            }
            Some(Record::Delivered(body)) => self.withdraw(&body),
            Some(Record::Absorbed(body)) => self.absorb(&body, open),
            Some(Record::WithdrawAll) => self.inputs.retain(|input| input.stage == Stage::Running),
            Some(Record::Dequeue) if self.removed > 0 => self.removed -= 1,
            Some(Record::Dequeue) => {
                if let Some(at) = self.find(|input| input.stage == Stage::Waiting) {
                    self.inputs[at].stage = Stage::Dequeued;
                    self.dequeue = Some((range.1, at));
                }
            }
            Some(Record::Human(body) | Record::Command(body))
                if !open && self.paired_command(&body) => {}
            Some(Record::Human(body) | Record::Command(body)) if open => self.command(&body),
            Some(Record::Human(body)) => {
                let at = self.find(|i| i.stage == Stage::Waiting && i.holds(&body));
                let mut input = Input::new(Some(body), Stage::Attached);
                input.command = true;
                match at {
                    Some(at) => self.inputs[at] = input,
                    None => self.inputs.push(input),
                }
            }
            Some(Record::Command(_)) => {}
            Some(Record::Prompt(body)) if open => {
                if let Some((_, head)) = prior
                    && let Some(exact) = dequeue_text(value)
                {
                    if let Some(offset) = dequeue_target(
                        &self.inputs[head..],
                        &exact,
                        |i| i.stage == Stage::Waiting,
                        |i| i.body.as_deref().filter(|_| i.exact),
                    ) {
                        self.inputs[head].stage = Stage::Waiting;
                        self.inputs[head + offset].stage = Stage::Running;
                        self.inputs
                            .extract_if(head..head + offset, |i| i.stage == Stage::Waiting)
                            .for_each(drop);
                    } else if self.inputs[head].holds(&body) {
                        self.inputs[head].stage = Stage::Running;
                    } else if !opened {
                        self.run(&body);
                    }
                } else {
                    self.run(&body);
                }
            }
            Some(Record::Prompt(_)) | None => {}
        }
        if opened {
            for input in &mut self.inputs {
                if matches!(input.stage, Stage::Dequeued | Stage::Attached) {
                    input.stage = Stage::Running;
                }
            }
        }
    }

    pub(super) fn closed(&mut self) {
        self.dequeue = None;
        self.inputs.retain(|input| input.stage != Stage::Running);
    }

    fn withdraw(&mut self, body: &str) {
        if let Some(at) = self.find(|i| i.holds(body) && i.stage != Stage::Running) {
            self.inputs.remove(at);
        }
    }

    fn absorb(&mut self, body: &str, open: bool) {
        let ran =
            |i: &Input| i.holds(body) && i.command && !i.absorbed && i.stage != Stage::Waiting;
        if let Some(at) = self.find(ran) {
            self.inputs[at].absorbed = true;
            return;
        }
        let taken = |i: &Input| i.holds(body) && !i.absorbed && i.stage != Stage::Running;
        if let Some(at) = self.find(taken) {
            let input = &mut self.inputs[at];
            input.absorbed = true;
            input.stage = if open {
                Stage::Running
            } else {
                Stage::Attached
            };
        }
    }

    fn command(&mut self, body: &str) {
        if self.paired_command(body) {
            return;
        }
        if let Some(at) = self.find(|i| i.holds(body) && i.stage != Stage::Running) {
            self.inputs[at].stage = Stage::Running;
            self.inputs[at].command = true;
        }
    }

    fn paired_command(&mut self, body: &str) -> bool {
        match self.find(|i| i.holds(body) && i.absorbed && !i.command) {
            Some(at) => {
                self.inputs[at].command = true;
                true
            }
            None => false,
        }
    }

    fn run(&mut self, body: &str) {
        if let Some(at) = self.find(|i| i.holds(body) && i.stage != Stage::Running) {
            self.inputs[at].stage = Stage::Running;
        }
    }

    fn find(&self, matches: impl Fn(&Input) -> bool) -> Option<usize> {
        self.inputs.iter().position(matches)
    }
}
