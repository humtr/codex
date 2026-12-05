# TermuxOrch

`@TermuxOrch` has independent development, release and service management.
For related `@TermuxOrch` Works, pass the same `project_scope` such as
`humtr/codex`. Set `project_name: "Wrapper"` on the first Work if you want a
shorter display name. Add `@branch` to the scope for a separate branch project.
Set `session_prefixes` to customize the role prefixes for each Work.
[Project and session naming](CONTRACT.md#3-project-organization-and-consistent-session-naming)

To make the optional local Orch tools available in a selected Codex profile,
run `codex mcp add termux-orch -- termux-orch mcp` with that profile's
`CODEX_HOME`. This applies to both `codex` and `codex -p chatgpt`. Use
`codex mcp list` to check the registration. In ChatGPT, use the configured
`@TermuxOrch` connector. Ask for the desired outcome in ordinary language.
The model selects tools based on what the session can finish itself. Once it
delegates a fixed sequence, Orch can launch the remaining shell steps and
deliver the result even if the conversation closes.
Owner operations return `state: queued` with an `operation_id`. Use
`orch_call(operation_status)` to read the settled receipt before using its
Work or participant IDs. Retry an interrupted connection with the original
`call_id` and payload.

For a project that routinely needs background execution, add a short routing
rule to its local Codex instructions. Have the model use the registered
`termux-orch` MCP when the user asks for work to continue after the session
closes, and have it discover `orch_work` through Code Mode when tools are
deferred. For a fixed sequence, have it register one plan with dependent steps
and return the receipt promptly. Ordinary questions can still be answered in
the current session.

For an isolated test set `ORCH_STATE_DIR` and `ORCH_RECEIPT_DIR` on the MCP
registration with `--env`, and use the same state and receipt directories for its relay.
The Codex MCP process may drop variables from the interactive shell's
environment.

[Contract](CONTRACT.md)

## Authenticated qualification

Verify caller attribution, typed results, Wait-Set wake and continuation,
parallel role settlement, and recovery of the original owner receipts after
restart. Verify that a same-ledger MCP/relay upgrade preserves admitted Work
and pending effects.
