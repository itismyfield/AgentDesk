use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use super::board::{Board, Case};
use super::definition::{Definition, LandingRules, OutputKind, Stage, digest};
use super::run::{
    Input, Kind, Outcome, Run, ScreenItem, ScreenMode, ScreenRequest, ScreenSource, ScreenTarget,
};
use super::verdict::{Refusal, Report, Status};

impl Definition {
    fn screen_mandatory(&self, stage: &Stage) -> bool {
        let split_only = self.splitter().is_some() && !self.before_split.contains(&stage.id);
        (!stage.optional() || split_only) && stage.level.is_none()
    }

    pub fn screen_locked(&self, stage: &Stage) -> bool {
        let Some(gate) = &self.screen_check else {
            return false;
        };
        let commit = self.stage(&gate.review).and_then(Stage::judges);
        let land = self.stage(&gate.check).and_then(Stage::judges);
        commit == Some(stage.id.as_str()) || land == Some(stage.id.as_str())
    }

    pub(super) fn valid_screen_check(&self) -> bool {
        let Some(gate) = &self.screen_check else {
            return true;
        };
        let Some(review) = self.stage(&gate.review) else {
            return false;
        };
        let Some(check) = self.stage(&gate.check) else {
            return false;
        };
        let Some(confirm) = self.stage(&gate.confirm) else {
            return false;
        };
        let commit = review.judges().and_then(|id| self.stage(id));
        let land = check.judges().and_then(|id| self.stage(id));
        [&gate.review, &gate.check, &gate.confirm]
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len()
            == 3
            && review.role().is_some()
            && commit.is_some_and(|stage| {
                self.screen_mandatory(stage)
                    && stage.drafts() == 1
                    && stage.maker().is_some_and(|maker| {
                        maker.each.is_none()
                            && maker.outputs.len() == 1
                            && maker.outputs.values().next() == Some(&OutputKind::Commit)
                    })
            })
            && check.tool().is_some()
            && land.is_some_and(|stage| {
                self.screen_mandatory(stage)
                    && stage.tool().is_some()
                    && stage.single_data_output().is_some()
                    && stage.maker().is_some_and(|maker| maker.each.is_none())
            })
            && confirm.judges() == check.judges()
            && matches!(confirm.role(), Some("verify" | "verifier"))
            && check.needs.contains(&gate.review)
            && confirm.needs.contains(&gate.review)
            && confirm.needs.contains(&gate.check)
            && [check, confirm].into_iter().all(|stage| {
                self.screen_mandatory(stage)
                    && stage.judge().is_some_and(|judge| judge.skip_if.is_none())
            })
            && self.screen_mandatory(review)
    }

    pub fn screen_landing_rules(&self, rules: &LandingRules) -> bool {
        let mut merges = self
            .stages
            .iter()
            .filter(|stage| {
                stage
                    .tool()
                    .is_some_and(|call| rules.tools.contains(&call.tool))
            })
            .peekable();
        if self.screen_check.is_none() {
            return !rules.screen_check || merges.peek().is_none();
        }
        if !rules.screen_check || !self.valid_screen_check() || merges.peek().is_none() {
            return false;
        }
        let Some(gate) = &self.screen_check else {
            return false;
        };
        let Some(check) = self.stage(&gate.check) else {
            return false;
        };
        let Some(land) = check.judges().and_then(|id| self.stage(id)) else {
            return false;
        };
        let Some(output) = land.single_data_output() else {
            return false;
        };
        check.tool().is_some_and(|call| call.tool == rules.verifier)
            && rules.input == format!("{}.{output}", land.id)
            && merges.all(|stage| {
                stage.maker().is_some_and(|maker| maker.each.is_none())
                    && self.screen_mandatory(stage)
                    && stage.needs.contains(&land.id)
            })
    }

    pub(super) fn screen_judge(&self, stage: &Stage) -> bool {
        self.screen_check
            .as_ref()
            .is_some_and(|gate| [&gate.review, &gate.check, &gate.confirm].contains(&&stage.id))
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Review {
    root: Uuid,
    items: Vec<ScreenItem>,
    manifest: String,
    inherited: Option<ScreenSource>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Results {
    version: u8,
    review_run: Uuid,
    manifest: String,
    repo: String,
    land_run: Uuid,
    pr: u64,
    head: String,
    instance: String,
    check_run: Option<Uuid>,
    source: Option<ScreenSource>,
    items: Vec<Observation>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Observation {
    id: String,
    status: ObservationStatus,
    observed_at: DateTime<Utc>,
    observation: String,
    evidence: Evidence,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum ObservationStatus {
    Passed,
    Failed,
    Unverified,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Evidence {
    Text { text: String },
    Artifact { hash: String },
    None,
}

fn bounded(text: &str, max: usize) -> bool {
    !text.trim().is_empty() && text.chars().count() <= max && !text.chars().any(char::is_control)
}

fn hex(text: &str, size: usize) -> bool {
    text.len() == size
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn list(value: &Value) -> Result<Vec<ScreenItem>, Refusal> {
    let invalid = || {
        Refusal::new(
            "screen_check_invalid",
            "화면 목록의 항목과 설명을 확인해 주세요.",
        )
    };
    if value.is_null() {
        return Err(Refusal::new(
            "screen_check_missing",
            "확인할 화면이 없으면 빈 목록을 적어 주세요.",
        ));
    }
    let mut items: Vec<ScreenItem> =
        serde_json::from_value(value.clone()).map_err(|_| invalid())?;
    let known = [
        "turn-relay",
        "session-switch",
        "projects-board",
        "agents-console",
        "discord-cards",
        "routines-schedule",
        "decisions-forum",
        "home-mobile-shell",
        "settings-connections",
        "desktop-handoff",
    ];
    items.sort_by(|a, b| a.id.cmp(&b.id));
    if items.len() > 32
        || items.windows(2).any(|pair| pair[0].id == pair[1].id)
        || items.iter().any(|item| {
            !bounded(&item.id, 64)
                || !bounded(&item.check, 240)
                || !item
                    .id
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                || !(known.contains(&item.id.as_str())
                    || item
                        .id
                        .strip_prefix("new-")
                        .is_some_and(|suffix| !suffix.is_empty()))
        })
        || value.to_string().len() > 32 * 1024
    {
        return Err(invalid());
    }
    Ok(items)
}

fn read<T: serde::de::DeserializeOwned>(run: &Run, key: &str) -> Option<T> {
    serde_json::from_value(run.evidence.get(key)?.clone()).ok()
}

fn qualified(run: &Run) -> bool {
    !run.open()
        && !run.voided()
        && run.revoked_at.is_none()
        && run.evidence["manual_redo"] != true
        && run.started_at.is_some()
}

impl ScreenRequest {
    fn same_results(&self, results: &Results) -> bool {
        results.version == self.version
            && results.review_run == self.review_run
            && results.manifest == self.manifest
            && results.land_run == self.target.land_run
            && results.pr == self.target.pr
            && results.head == self.target.head
            && results.check_run == self.check_run
            && results.source == self.source
    }
}

impl Case {
    fn screen_run(&self, id: Uuid) -> Option<&Run> {
        self.runs.iter().find(|run| {
            run.id == id
                && run.item_uid == self.item_uid
                && run.pipeline_revision_id == self.revision_id
        })
    }

    fn screen_predecessor(&self, run: &Run) -> Option<&Run> {
        self.runs
            .iter()
            .filter(|old| old.beside(run) && old.attempt < run.attempt)
            .max_by_key(|old| old.attempt)
            .filter(|old| {
                old.item_uid == run.item_uid
                    && old.pipeline_revision_id == run.pipeline_revision_id
                    && qualified(old)
                    && matches!(old.kind, Kind::Work | Kind::Skip)
            })
    }

    pub(super) fn reserve_screen(&self, run: &mut Run, request: Option<&ScreenRequest>) {
        if let Some(request) = request {
            run.evidence["screen_request"] = json!(request);
        }
        if run.kind == Kind::Skip
            && self
                .definition
                .screen_check
                .as_ref()
                .is_some_and(|gate| gate.review == run.stage_id)
        {
            run.evidence["screen_predecessor"] =
                json!(self.screen_predecessor(run).map(|old| old.id));
        }
    }

    fn valid_review(&self, run: &Run) -> Option<Review> {
        let review: Review = read(run, "screen_review")?;
        let original = self.screen_run(review.root)?;
        let root: Review = read(original, "screen_review")?;
        let judged = |by: &Run| {
            by.kind == Kind::Work
                && matches!(
                    by.outcome,
                    Some(Outcome::Passed | Outcome::Failed | Outcome::Rejected)
                )
        };
        if !qualified(run)
            || !qualified(original)
            || !(judged(run) || run.kind == Kind::Skip && run.ended(Outcome::Passed))
            || !judged(original)
            || original.agent().is_none()
            || !original.beside(run)
            || root.root != original.id
            || root.items != review.items
            || review.manifest != format!("sha256:{}", digest(&review.items))
            || list(&json!(review.items)).ok()? != review.items
        {
            return None;
        }
        Some(review)
    }

    pub(super) fn screen_skip(&self, run: &mut Run) -> bool {
        if !self
            .definition
            .screen_check
            .as_ref()
            .is_some_and(|gate| gate.review == run.stage_id)
        {
            return true;
        }
        let inherited = self
            .screen_predecessor(run)
            .filter(|old| run.evidence["screen_predecessor"] == json!(old.id))
            .and_then(|old| self.valid_review(old));
        let Some(mut inherited) = inherited else {
            run.evidence["screen_error"] = json!("screen_review_source_missing");
            return false;
        };
        inherited.inherited = self.screen_source(&inherited, &run.instance_key, None);
        run.evidence["screen_review"] = json!(inherited);
        true
    }

    fn proof(&self, run: &Run, request: &ScreenRequest) -> Option<Results> {
        let results: Results = read(run, "screen_results")?;
        let wanted = if request.mode == ScreenMode::Observe {
            &request.items[..]
        } else {
            &[]
        };
        (qualified(run)
            && run.kind == Kind::Work
            && run.ended(Outcome::Passed)
            && request.same_results(&results)
            && results
                .items
                .iter()
                .map(|item| &item.id)
                .eq(wanted.iter().map(|item| &item.id))
            && results
                .items
                .iter()
                .all(|item| item.status == ObservationStatus::Passed))
        .then_some(results)
    }

    fn screen_source(
        &self,
        review: &Review,
        key: &str,
        omit: Option<Uuid>,
    ) -> Option<ScreenSource> {
        let gate = self.definition.screen_check.as_ref()?;
        let latest = |stage: &str, observe: bool| {
            self.runs
                .iter()
                .filter(|run| {
                    run.at(stage, key)
                        && run.item_uid == self.item_uid
                        && run.pipeline_revision_id == self.revision_id
                })
                .filter_map(|run| {
                    let request: ScreenRequest = read(run, "screen_request")?;
                    (request.root_review_run == review.root
                        && request.manifest == review.manifest
                        && Some(request.review_run) != omit
                        && (!observe || request.mode == ScreenMode::Observe))
                        .then_some((run, request))
                })
                .max_by_key(|(run, _)| run.attempt)
        };
        let (check, request) = latest(&gate.check, true)?;
        let (confirm, confirmed) = latest(&gate.confirm, true)?;
        let tool = self.definition.stage(&gate.check)?.tool()?;
        if request.tool_digest != digest(self.tools.get(&tool.tool)?) {
            return None;
        }
        let result = self.proof(check, &request)?;
        let confirmation = self.proof(confirm, &confirmed)?;
        if check.executor.tool().is_none()
            || confirm.agent().is_none()
            || confirmed.check_run != Some(check.id)
            || request.review_run != confirmed.review_run
            || request.target != confirmed.target
            || result.repo != confirmation.repo
            || result.instance != confirmation.instance
        {
            return None;
        }
        let source = ScreenSource {
            check_run: check.id,
            confirm_run: confirm.id,
            head: result.head,
            repo: result.repo,
        };
        let (recent, recent_request) = latest(&gate.check, false)?;
        if recent.id != check.id
            && (recent_request.mode != ScreenMode::Inherit
                || recent_request.source.as_ref() != Some(&source)
                || self.proof(recent, &recent_request).is_none())
        {
            return None;
        }
        Some(source)
    }

    pub(super) fn screen_needed(&self, stage: &Stage) -> bool {
        let Some(gate) = &self.definition.screen_check else {
            return false;
        };
        let land = self.definition.stage(&gate.check).and_then(Stage::judges);
        stage.id == gate.check
            || stage.id == gate.confirm
            || stage.maker().is_some() && land.is_some_and(|id| stage.needs.contains(id))
    }

    pub(super) fn screen_request(
        &self,
        board: &Board,
        stage: &Stage,
        key: &str,
        input: &Input,
    ) -> Option<ScreenRequest> {
        let gate = self.definition.screen_check.as_ref()?;
        let active = &self.runs[board.made(&gate.review, key)?];
        let review = self.valid_review(active)?;
        let land = self.definition.stage(&gate.check)?.judges()?;
        let output = self.definition.stage(land)?.single_data_output()?;
        let current = &self.runs[board.made(land, key)?];
        let reference = input
            .refs
            .iter()
            .find(|reference| {
                reference.run_id == current.id
                    && reference.stage == land
                    && reference.output == output
            })?
            .clone();
        let value = current
            .outputs
            .as_ref()?
            .first()?
            .outputs
            .get(output)?
            .value
            .as_ref()?;
        let head = value["head"]
            .as_str()
            .filter(|head| hex(head, 40))?
            .to_owned();
        let pr = value["pr"].as_u64().filter(|pr| *pr > 0)?;
        let source = review.inherited.clone().filter(|source| {
            self.screen_source(&review, key, Some(active.id)).as_ref() == Some(source)
        });
        let mode = if review.items.is_empty() {
            ScreenMode::None
        } else if source.is_some() {
            ScreenMode::Inherit
        } else {
            ScreenMode::Observe
        };
        let tool = self.definition.stage(&gate.check)?.tool()?;
        let mut request = ScreenRequest {
            version: 1,
            mode,
            review_run: active.id,
            root_review_run: review.root,
            manifest: review.manifest,
            target: ScreenTarget {
                land_run: current.id,
                pr,
                head,
                reference,
            },
            items: review.items,
            source,
            tool_digest: digest(self.tools.get(&tool.tool)?),
            check_run: None,
            confirm_run: None,
        };
        if stage.id != gate.check {
            let check = &self.runs[board.made(&gate.check, key)?];
            let result = self.proof(check, &request)?;
            if result.repo.is_empty() {
                return None;
            }
            request.check_run = Some(check.id);
        }
        if stage.id != gate.check && stage.id != gate.confirm && mode == ScreenMode::Observe {
            let confirm = &self.runs[board.made(&gate.confirm, key)?];
            self.proof(confirm, &request)?;
            request.confirm_run = Some(confirm.id);
        }
        Some(request)
    }

    pub(super) fn screen_exempt(&self, stage: &Stage, request: &ScreenRequest) -> bool {
        self.definition
            .screen_check
            .as_ref()
            .is_some_and(|gate| gate.confirm == stage.id)
            && request.mode != ScreenMode::Observe
    }

    pub(super) fn record_screen(
        &self,
        run: &mut Run,
        report: &Report,
        written: &Value,
    ) -> Result<Vec<String>, Refusal> {
        let gate = self.definition.screen_check.as_ref();
        let review = gate.is_some_and(|gate| gate.review == run.stage_id)
            && run.kind == Kind::Work
            && run.agent().is_some();
        let check = gate.is_some_and(|gate| gate.check == run.stage_id)
            && run.kind == Kind::Work
            && run.executor.tool().is_some();
        let confirm = gate.is_some_and(|gate| gate.confirm == run.stage_id)
            && run.kind == Kind::Work
            && run.agent().is_some();
        let ended = matches!(report.status, Status::Ok | Status::Failed);
        if written.get("screen_check").is_some() && !(review && ended)
            || written.get("screen_results").is_some() && !((check || confirm) && ended)
        {
            return Err(Refusal::new("screen_report_not_allowed", &run.stage_id));
        }
        if !ended {
            return Ok(Vec::new());
        }
        if report.status == Status::Ok
            && run.kind == Kind::Work
            && let Some(land) = gate
                .and_then(|gate| self.definition.stage(&gate.check))
                .and_then(Stage::judges)
                .and_then(|id| self.definition.stage(id))
            && land.id == run.stage_id
        {
            let target = land
                .single_data_output()
                .and_then(|output| report.outputs.get(output));
            if target.is_none_or(|value| {
                !value["head"].as_str().is_some_and(|head| hex(head, 40))
                    || !value["pr"].as_u64().is_some_and(|pr| pr > 0)
            }) {
                return Err(Refusal::new("screen_target_invalid", &land.id));
            }
        }
        if review {
            let items = list(&report.screen_check)?;
            let manifest = format!("sha256:{}", digest(&items));
            run.evidence["screen_review"] = json!(Review {
                root: run.id,
                items,
                manifest,
                inherited: None,
            });
        }
        if !(check || confirm) {
            return Ok(Vec::new());
        }
        let invalid = || Refusal::new("screen_evidence_invalid", &run.stage_id);
        let request: ScreenRequest = read(run, "screen_request").ok_or_else(invalid)?;
        let mut results: Results =
            serde_json::from_value(report.screen_results.clone()).map_err(|_| invalid())?;
        if !request.same_results(&results)
            || !bounded(&results.repo, 200)
            || !bounded(&results.instance, 128)
            || request
                .source
                .as_ref()
                .is_some_and(|source| source.repo != results.repo)
            || report.screen_results.to_string().len() > 32 * 1024
        {
            return Err(invalid());
        }
        results.items.sort_by(|a, b| a.id.cmp(&b.id));
        let wanted = if request.mode == ScreenMode::Observe {
            &request.items[..]
        } else {
            &[]
        };
        if !results
            .items
            .iter()
            .map(|item| &item.id)
            .eq(wanted.iter().map(|item| &item.id))
        {
            return Err(Refusal::new("screen_results_mismatch", &run.stage_id));
        }
        if confirm {
            let previous = request
                .check_run
                .and_then(|id| self.screen_run(id))
                .and_then(|run| read::<Results>(run, "screen_results"))
                .ok_or_else(invalid)?;
            if previous.repo != results.repo || previous.instance != results.instance {
                return Err(invalid());
            }
        }
        let mut missed = Vec::new();
        for item in &results.items {
            let evidence = match &item.evidence {
                Evidence::Text { text } => bounded(text, 2048),
                Evidence::Artifact { hash } => hash
                    .strip_prefix("sha256:")
                    .is_some_and(|hash| hex(hash, 64)),
                Evidence::None => item.status != ObservationStatus::Passed,
            };
            if !evidence
                || !bounded(&item.observation, 2048)
                || item.observed_at < run.reserved_at
                || item.observed_at > self.now
            {
                return Err(invalid());
            }
            match item.status {
                ObservationStatus::Passed => {}
                ObservationStatus::Failed => missed.push(format!(
                    "screen_check_failed: {} — {}",
                    item.id, item.observation
                )),
                ObservationStatus::Unverified => {
                    return Err(Refusal::new("screen_check_unverified", &item.id));
                }
            }
        }
        run.evidence["screen_results"] = json!(results);
        Ok(missed)
    }

    pub fn screen_gate_proofs(
        &self,
        run: &Run,
        rules: &LandingRules,
        repo: &str,
    ) -> Option<Vec<Uuid>> {
        if !self.definition.screen_landing_rules(rules) {
            return None;
        }
        let board = self.board();
        let slot = board.slot(&run.stage_id, &run.instance_key)?;
        let request = slot.screen.as_ref()?;
        if run.input_digest != slot.digest || run.evidence["screen_request"] != json!(request) {
            return None;
        }
        let (land, output) = rules.input.split_once('.')?;
        if request.target.reference.stage != land
            || request.target.reference.output != output
            || !run.input.refs.contains(&request.target.reference)
        {
            return None;
        }
        let land_value = self
            .screen_run(request.target.land_run)?
            .outputs
            .as_ref()?
            .first()?
            .outputs
            .get(output)?
            .value
            .as_ref()?;
        if land_value
            .get("repo")
            .is_some_and(|value| value.as_str() != Some(repo))
        {
            return None;
        }
        let check = self.screen_run(request.check_run?)?;
        let results: Results = read(check, "screen_results")?;
        if results.repo != repo
            || check.executor.tool().map(String::as_str) != Some(rules.verifier.as_str())
        {
            return None;
        }
        let mut proof = vec![check.id];
        if let Some(id) = request.confirm_run {
            let confirmed: Results = read(self.screen_run(id)?, "screen_results")?;
            if confirmed.repo != repo || confirmed.instance != results.instance {
                return None;
            }
        }
        if let Some(source) = &request.source {
            if source.repo != repo {
                return None;
            }
            proof.push(source.check_run);
        }
        Some(proof)
    }
}

pub fn screen_report_artifacts(report: &Value) -> Vec<&str> {
    report["screen_results"]["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| item["evidence"]["kind"] == "artifact")
        .filter_map(|item| item["evidence"]["hash"].as_str())
        .collect()
}
