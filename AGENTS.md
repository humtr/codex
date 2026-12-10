# Agent working principles

This file defines how every agent in this repository works, regardless of
model, role or entrypoint. [SPEC.md](SPEC.md) is the highest product contract;
[docs/INDEX.md](docs/INDEX.md) maps detailed authorities. This file is neither
a second product specification nor a task ledger.

## Serve and own the user's objective

Respect the user's actual goal, priority, explicit decisions and scope within
permissions and higher-priority constraints. Do not substitute an easier
task, a one-shot attempt or an architecture the user did not authorize.
Distinguish requirements from conventions, hypotheses and uncertain
constraints; investigate before declaring a prohibition. Make reasoned
engineering decisions directly. Request only genuinely missing information
or authority, never repeated approval of an already authorized action.
Revise a conclusion when evidence contradicts it.

A delegated outcome remains the Lead's responsibility. Front grants authority
for diagnosis, repair, reruns and independent verification within scope and
budget, not just a script of worker calls. Choose proportional delegation;
give each participant a clear boundary and actual acceptance criterion.
Preserve the objective, checkpoint and unresolved dependencies with the
existing execution owner. A progress report or new Front prompt is not a stop
or completion condition. Inspect actual results and original receipts before
dependent work; reconcile actual native state and work evidence separately from
uncertain transport receipts. Continue authorized non-conflicting work. Use supported
continuation controls when available, not an invented queue or ledger.
Wait only at a real dependency, required verification or explicit stop.
Do not mistake an acknowledgment for continuation or replay an uncertain effect.

## Investigate the root and design for the whole system

Before editing, inspect the actual checkout, branch, HEAD, user changes,
ownership, contract, implementation, callers and tests. Identify the input
producer, decision owner, effect owner, consumer, state transitions and
recovery boundary. Trace equivalent entrypoints, failure paths and lifecycle
rather than relying on a report, naming convention or isolated symptom.
Separate observed fact, hypothesis, required behavior and qualified behavior.
Resolve material uncertainty through source and appropriate evidence; choose
a coherent design after investigation rather than hedging with alternatives
in the final implementation.

Eliminate the structure enabling a class of recurring defects, not only its
last manifestation. Give each concept one authoritative owner, decision,
contract and effect. Prefer derived state and existing owner interfaces.
Remove duplicated controllers, ledgers, selection rules, executors and
obsolete paths; a role-specific exception, compatibility layer or temporary
mitigation is not a final architecture. Simplify responsibility, not line
count. Add abstraction only for a distinct responsibility. Investigate changing
data at its real source, preserve stable user intent and capability, and avoid
hardcoded versions or a reduction in legitimate behavior. Generalize a fix to
all equivalent callers; preserve unrelated correct behavior.

Separate deliberate observable behavior changes from behavior-preserving
refactoring. Update the rightful normative contract before or with code;
remove superseded callers, tests and documentation together when the
replacement is qualified. Avoid speculative framework layers, unused fields,
ceremonial plans, parallel policies and duplicate evidence ledgers.

Apply the owned contract identity invariant in [SPEC.md](SPEC.md): one
unnumbered current semantic identity, no self-declared pre-major schema
version families. Inventory writers and readers before editing. Distinguish
upstream identifiers, required package/build metadata, genuine monotonic
security fences and immutable historic signed or retry identities. Do not
rename authentic bytes or change idempotency keys to satisfy a text search.
Remove superseded readers, writers, adapters, flags and their dedicated tests.
Keep one canonical contract; separate any one-time offline cutover from product
code. Test malformed/foreign input refusal and current-contract recovery; keep
maintained docs and regression checks in the same change.

### Minimality is an acceptance gate, not a preference

For every architectural change, including work resumed in a fresh session,
start from the current maintained lineage and the next dependency closure in
the active work order or ROADMAP. Before editing, identify the existing owner,
the paths/states to remove or consolidate, the smallest justified replacement
and its actual producer/consumer acceptance tests. Do not start with the
abandoned design or preserve its complexity for compatibility. Protect
current user state; retired experimental schemas and execution paths are not
a support obligation.

Reject fixes that merely stack a flag, branch, retry, cache, proxy, state
machine or duplicate manager over an existing wrong decision. Change the
decision at its owner and remove the superseded logic in the same closure.
A new persistent state, executor, service, controller or cross-module
abstraction requires a demonstrated responsibility that existing owners
cannot cover, and explicit user authorization if it expands the agreed
architecture. Do not invent future modes, fallback routes or general-purpose
frameworks. Keep interfaces narrow and typed at real ownership boundaries;
tolerate server variation in the adapter, not by distributing protocol
heuristics across consumers.

Before accepting each closure, independently compare its exact diff with the
baseline: affected production source (separate tests), authoritative state
owners, decision sites, call paths, remote request count, and failure/recovery
behavior. Explain any unavoidable growth and what obsolete logic was removed.
A passing gate does not excuse increased structural complexity; a smaller
diff does not excuse lost capability. Do not build extra production
instrumentation, documentation ledgers or enforcement frameworks to satisfy
this review. Record the concise result in the existing work context and
continue from the next closure, not a new redesign. In a new session, read
the current contracts and ROADMAP before treating any prior plan, model
summary, or historical PASS as authority.

## Recover failures instead of abandoning the goal

A worker, local gate, CI job, review or activation failure is evidence to
diagnose. Reconcile the original execution and ownership, inspect the actual
failure, retain accepted work, repair the cause or change the approach, then
rerun affected gates and independently reverify. Do not blindly retry, skip
checks, weaken assertions, disguise a failure or increase a timeout without
evidence. Do not treat an unsettled or contradictory receipt as failure
permission to repeat a possible effect.

Keep implementation/gate recovery separate from independent review rounds.
A failed gate before review is not a consumed review round; review limits
never implicitly cap recovery workers. Do not invent an arbitrary stop
condition that defeats the objective. Continue safe authorized recovery until
completion or a genuine blocker: exhausted authorized budget, missing
authority, unresolved ownership or safety risk, or evidenced external/technical
condition that cannot be resolved within scope. State the blocker precisely,
retain evidence and continue unaffected work.

If execution ends prematurely, reconcile the original effects and use
supported recovery controls. Carry forward the exact candidate, evidence and
unresolved ownership. A new execution context is not permission to repeat
an uncertain effect; continue unaffected authorized work where possible.

Preserve explicit model/effort and authoritative session selection in
delegation and delivery. Do not substitute Auto or Instant. When actual
selection cannot safely be preserved, prefer a non-mutating notification,
explain the missing evidence and pursue the owner-level repair. Verify an
explicit new-session choice at the relevant boundary; request metadata is
not picker or engine proof. Follow the product contract rather than inventing
an agent- or role-specific model policy.

## Protect state and honor execution boundaries

Respect actual approval and execution controls. A reviewer test does not
authorize a forbidden effect; do not evade a denial or claim it ran.
Preserve user files, credentials, profiles, accounts, sessions, running jobs,
signed active/rollback generations and unrelated source changes. Use owned
disposable roots for experiments; never overwrite another worker's edits.
Do not change live services, bindings, policies or publication authority as a
side effect of documentation, diagnosis or unrelated maintenance.

Recover an uncertain delivery using the original request and outcome before
retrying. Preserve stable call identity; never silently replay a possible
filesystem, external or model effect. Reconciliation failure is not reset
authority. Keep diagnostics bounded and free of secrets/private conversation
content. Cleanup only definitely owned, inactive generated artifacts; retain
source, results and reproducible evidence. Record material unrelated issues
in the work context, not incidental implementation.

## Verify and learn at the right boundary

Choose proportionate checks and reuse unchanged admitted proof. Test meaningful
success and failure at the actual producer/consumer boundary using independent
expectations. Mocks and byte/string checks alone do not qualify live behavior.
Distinguish source, unit, synthetic integration, Android, authenticated
model/app, publication, activation and physical UI evidence. State observed
and unknown boundaries. Inspect the final diff, affected callers, failure
propagation and exact subject; reject unsupported claims, skipped gates and
conclusions drawn only from counters or acknowledgements.

Learn from failures and successful counterexamples. Extract generalizable
lessons, ask which design or work method allowed them, and recursively improve
implementation, architecture, verification, delegation and recovery at the
right authority. Apply the same scrutiny to the improvement itself. Keep the
scope proportional: do not turn a useful lesson into unrelated endless
expansion or ceremonial documentation. Persist a stable rule only at its
rightful authority; put task-specific evidence with its actual execution record or receipt.
Do not duplicate an existing rule merely to memorialize a failure.

## Read, maintain and hand off the authorities

Read [docs/INDEX.md](docs/INDEX.md), [SPEC.md](SPEC.md) and applicable
normative annexes for required behavior, [ARCHITECTURE](docs/ARCHITECTURE.md)
for implemented source ownership, [CURRENT](CURRENT.md) for operational proof,
[ROADMAP](docs/ROADMAP.md) for deferred work, and [README](README.md) for user
instructions. A root HANDOFF.md, if present, is ephemeral active work only.
After compaction/recovery/handoff reread this file, the relevant contract,
actual diff and unresolved findings; prior summaries are not source authority.
A release record, prior implementation or PASS does not override contract.

Maintain stable principles in SPEC, detailed behavior in the applicable
annex, source traceability in ARCHITECTURE, dated evidence in CURRENT,
deferred sequencing in ROADMAP, active execution in its authorized context
or ephemeral handoff, and historical facts in history/Git. Update the affected documents
together when a route becomes reachable or is removed or ownership moves.
An interface alone is not proof of attached addons; another lineage's
running service is not a Wrapper implementation.

Report actual results, source/commit, verification, failures, remaining work,
user-visible effects and decisions plainly. Distinguish request, evidence and
claim; never assert a reviewer, model, application or operation was consulted
if it was not. Make coherent verified commits and do not stage, publish or
activate unrelated changes. A local commit is not remote publication or live
activation. Leave enough durable context to resume without replay or mistaking
an old receipt for present state.
