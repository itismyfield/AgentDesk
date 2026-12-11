# Decision forum intake

Implementation base `48991fcc58e2d81e24e702b3aa77bb98adb3f328`. The model starts at
the durable publication intent and treats Discord reconciliation and control activation
as one step. The selection and each opinion ID occupy separate delivery slots. A
selection and its delivery slot enter the ledger together.

`AtMostOneWrite` checks the writer fence. `AdmissionSurvives` checks custody across a
restart and `SelectionRecorded` ties the first choice to its approval. A restart with
uncertain write evidence can reach a terminal unknown outcome. A click before the
initial reservation keeps its pending input. Under delivery progress assumptions,
each approved input reaches a terminal outcome and a settled selection closes the post.
