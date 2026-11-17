{# PORT duet.adapters_readonly from prompts/legacy/duet/adapters-readonly.txt. Optimised in step 2 (see spec/PROMPT-PORT.md, "Optimisation notes: duet-lead-readonly"). -#}
{# PY listed this file only for an OpenCode lead, whose runner had no read-only tool list. The duet prompts include it when duet.lead_readonly is set (D-61). -#}
{# D-61: included by the duet prompts when duet.lead_readonly is set: the lead's worktree is bound read-only (bwrap), or its adapter is OpenCode. -#}
Read-only role: do not edit, create or delete files, and do not commit. Read files and run read-only commands only. The worker edits this same work tree, so a write from you would change files under its packet.
