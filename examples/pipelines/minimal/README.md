# minimal pipeline (example instance)

The smallest complete pipeline: one worker agent does the work and reviews it.

    submit minimal <target>
      -> work    worker (claude-sonnet-5-5)  changes the repository, role: work
      -> review  worker                       accepts, or rejects with evidence, role: review
         reject -> work again (max_rounds 3); unclear -> held for a person
      -> complete

Use it as the starting point for `kads init --template minimal`, then add roles and steps
(`kads role add`, `kads step add`) or copy a role into a second agent.

Check and simulate it:

    kads --home examples/pipelines/minimal config check
    kads sim examples/pipelines/minimal --scenario examples/pipelines/minimal/scenarios/basic.toml

The scenario's worker steps are consumed in order: work, review (reject), work, review (accept).
