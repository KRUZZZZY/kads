{# PORT train.ci-sol-evidence-reason from prompts/legacy/train/ci-sol-evidence-reason.txt #}
{# PORT-GAP: id train.ci.sol-evidence-reason. DATA, not a standalone prompt: the `why` argument of train_sol.note_failure() for "CI green but no verified ctest evidence"; printed inside the Sol brief under "What failed". Python inputs: sha -> unit.data.ci_source_sha; path of the retrieved test log -> unit.data.ci_log_path. #}
{%- set sha = unit.data.ci_source_sha if unit.data.ci_source_sha is defined else "" -%}
{%- set log_path = unit.data.ci_log_path if unit.data.ci_log_path is defined else "" -%}
Hosted CI reports success without verified nonzero ctest evidence; SHA {{ sha }}; see {{ log_path }}. Inspect CI configuration/logs; preserve all tests and gates.
