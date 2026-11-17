{# PORT duet.adapters_readonly from prompts/legacy/duet/adapters-readonly.txt #}
{# PORT-GAP: Injected by run_opencode() (adapters.py:281-283) in front of the prompt whenever write=False, i.e. for every lead call whose profile adapter is opencode (DeepSeek). The claude and codex adapters add nothing like it. Only agents whose runner is an opencode model and whose role is read-only (the duet lead) should list this file; no context key expresses the condition. #}
READ-ONLY ROLE: do not edit, create or delete files and do not commit; read files and run read-only commands only.
