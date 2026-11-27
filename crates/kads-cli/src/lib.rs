//! The `kads` command line: argument model, the config-home context, and one module per
//! subcommand group. `main.rs` parses [`cli::Cli`] and hands it to [`run`].

pub mod change;
pub mod check;
pub mod cli;
pub mod ctx;
pub mod session_unit;
pub mod dispatch_cmds;
pub mod doctor;
pub mod flow_cmd;
pub mod import;
pub mod init;
pub mod lane;
pub mod lane_test;
pub mod log;
pub mod mcp_cmds;
pub mod ops_cmds;
pub mod patrol;
pub mod pipeline_cmds;
pub mod policy;
pub mod prove_cmd;
pub mod reliability;
pub mod render;
pub mod review_cover;
pub mod roles_cmds;
pub mod runners;
pub mod sandbox_cmds;
pub mod schema;
pub mod sim;
pub mod stats;
pub mod status;
pub mod stuck;
pub mod supervisor;
pub mod task_cmds;
pub mod telegram;
pub mod templates;
pub mod ui_cmds;
pub mod usage;
pub mod observe;

use cli::{AgentCmd, Cmd, ConfigCmd, DoctorCmd, FlowCmd, LaneCmd, PipelineCmd, PolicyCmd, PromptCmd, RoleCmd, StepCmd};
use ctx::Ctx;

/// Run one parsed command line. Returns the process exit code: 0 on success, 1 when the command
/// ran but failed (a rejected edit, an invalid config, a missing name).
pub fn run(cli: cli::Cli) -> anyhow::Result<i32> {
    // The delegate relay runs in a session's jail with no KADS home: it needs none (D-124).
    if let Cmd::DelegateRelay { socket } = &cli.command {
        let stdin = std::io::stdin();
        kads_mcp::relay::serve_relay(socket, stdin.lock(), std::io::stdout())?;
        return Ok(0);
    }
    // The Agent budget hook runs inside a Claude session's jail, with no KADS home either.
    if let Cmd::AgentBudget { state, limits } = &cli.command {
        let limits: Vec<(String, u32)> = limits
            .iter()
            .filter_map(|l| l.split_once('=').and_then(|(n, v)| v.parse().ok().map(|v| (n.to_string(), v))))
            .collect();
        let mut input = String::new();
        let _ = std::io::Read::read_to_string(&mut std::io::stdin(), &mut input);
        return Ok(match kads_job::solo::agent_budget(state, &limits, &input) {
            Ok(()) => 0,
            Err(why) => {
                eprintln!("{why}");
                2
            }
        });
    }
    let ctx = Ctx::resolve(cli.home, &cli.instance)?;
    let now = cli.now;
    match cli.command {
        Cmd::Init { force, template } => init::run(&ctx, force, &template),
        Cmd::Config { command } => match command {
            ConfigCmd::Check { explain_legacy } => check::run(&ctx, explain_legacy),
            ConfigCmd::Schema { file, out } => schema::run(file.as_deref(), out.as_deref()),
            ConfigCmd::History { since } => task_cmds::config_history(&ctx, now.as_deref(), since.as_deref()),
        },
        Cmd::Log(args) => log::run(&ctx, &args),
        Cmd::Task { id, json, md } => task_cmds::task(&ctx, &id, json, md),
        Cmd::Tasks {
            step,
            state,
            outcome,
            role,
            since,
            json,
        } => task_cmds::tasks(
            &ctx,
            now.as_deref(),
            &task_cmds::TasksOpts {
                step,
                state,
                outcome,
                role,
                since,
                json,
            },
        ),
        Cmd::Export { since, format } => task_cmds::export(&ctx, now.as_deref(), since.as_deref(), &format),
        Cmd::Decisions {
            unit,
            role,
            since,
            json,
            report,
        } => task_cmds::decisions(
            &ctx,
            now.as_deref(),
            &task_cmds::DecisionsOpts {
                unit,
                role,
                since,
                json,
                report,
            },
        ),
        Cmd::Prompt { command } => match command {
            PromptCmd::Render { unit, step, agent } => {
                task_cmds::prompt_render(&ctx, now.as_deref(), &unit, &step, agent.as_deref())
            }
            PromptCmd::Diff { run_a, run_b } => task_cmds::prompt_diff(&ctx, run_a, run_b),
        },
        Cmd::Lane { command } => match command {
            LaneCmd::List { json } => lane::list(&ctx, json),
            LaneCmd::Show { name } => lane::show(&ctx, &name),
            LaneCmd::Enable { name } => lane::set_enabled(&ctx, &name, true),
            LaneCmd::Disable { name } => lane::set_enabled(&ctx, &name, false),
            LaneCmd::Set { name, assignments } => lane::set(&ctx, &name, &assignments),
            LaneCmd::Add {
                name,
                pairing,
                model,
                effort,
                account,
            } => lane::add(
                &ctx,
                &name,
                &lane::Runner {
                    pairing,
                    model,
                    effort,
                    account,
                },
            ),
            LaneCmd::Remove { name } => lane::remove(&ctx, &name),
            LaneCmd::Clone { src, new } => lane::clone(&ctx, &src, &new),
            LaneCmd::Test { name, json, timeout_s } => lane_test::run(&ctx, &name, json, timeout_s),
        },
        Cmd::Role { command } => match command {
            RoleCmd::List => roles_cmds::role_list(&ctx),
            RoleCmd::Show { name } => roles_cmds::role_show(&ctx, &name),
            RoleCmd::Add {
                name,
                kind,
                agent,
                prompt,
                output,
                engine,
                command,
            } => roles_cmds::role_add(
                &ctx,
                roles_cmds::RoleAdd {
                    name: &name,
                    kind: &kind,
                    agent: agent.as_deref(),
                    prompt: prompt.as_deref(),
                    output: output.as_deref(),
                    engine: engine.as_deref(),
                    command: &command,
                },
            ),
            RoleCmd::Clone { src, new } => roles_cmds::role_clone(&ctx, &src, &new),
            RoleCmd::Rm { name } => roles_cmds::role_rm(&ctx, &name),
            RoleCmd::Set { name, assignments } => roles_cmds::role_set(&ctx, &name, &assignments),
        },
        Cmd::Agent { command } => match command {
            AgentCmd::List => roles_cmds::agent_list(&ctx),
            AgentCmd::Show { name } => roles_cmds::agent_show(&ctx, &name),
            AgentCmd::Add {
                name,
                model,
                effort,
                pairing,
                account,
            } => roles_cmds::agent_add(
                &ctx,
                &name,
                &roles_cmds::AgentRunner {
                    model,
                    effort,
                    pairing,
                    account,
                },
            ),
            AgentCmd::Clone { src, new } => roles_cmds::agent_clone(&ctx, &src, &new),
            AgentCmd::Rm { name } => roles_cmds::agent_rm(&ctx, &name),
            AgentCmd::Set { name, assignments } => roles_cmds::agent_set(&ctx, &name, &assignments),
        },
        Cmd::Step { command } => match command {
            StepCmd::List => roles_cmds::step_list(&ctx),
            StepCmd::Add {
                name,
                role,
                after,
                next,
                from,
            } => roles_cmds::step_add(&ctx, &name, &role, after.as_deref(), &next, &from),
            StepCmd::Rm { name } => roles_cmds::step_rm(&ctx, &name),
            StepCmd::Move { name, after } => roles_cmds::step_move(&ctx, &name, after.as_deref()),
            StepCmd::Set { name, assignments } => roles_cmds::step_set(&ctx, &name, &assignments),
        },
        Cmd::Pipeline { command } => match command {
            PipelineCmd::Show { graph, mermaid } => roles_cmds::pipeline_show(&ctx, graph, mermaid),
            PipelineCmd::Set { assignments } => roles_cmds::pipeline_set(&ctx, &assignments),
        },
        Cmd::Policy { command } => match command {
            PolicyCmd::List { json } => policy::list(&ctx, json),
            PolicyCmd::Enable { name } => policy::set_enabled(&ctx, &name, true),
            PolicyCmd::Disable { name } => policy::set_enabled(&ctx, &name, false),
            PolicyCmd::Explain { name } => policy::explain(&ctx, &name),
        },
        Cmd::Status { json, view_model, panel } => {
            if panel {
                ui_cmds::print_panel(&ctx, now.as_deref())
            } else {
                status::run(&ctx, json, view_model, now.as_deref())
            }
        }
        Cmd::Tui { refresh } => ui_cmds::tui(&ctx, &refresh),
        Cmd::Agents { json, recent } => observe::agents(&ctx, now.as_deref(), json, recent),
        Cmd::Health { json } => observe::run_health(&ctx, now.as_deref(), json),
        Cmd::ImportLegacy {
            path,
            dry_run,
            json,
        } => import::run(&ctx, &path, dry_run, json),
        Cmd::Why {
            lane,
            unit,
            train,
            all,
            json,
            explain_rank,
        } => dispatch_cmds::why(
            &ctx,
            now.as_deref(),
            &dispatch_cmds::WhyOpts {
                lane,
                unit,
                train,
                all,
                json,
                explain_rank,
            },
        ),
        Cmd::Slots { json, explain_rank } => dispatch_cmds::slots(&ctx, now.as_deref(), json, explain_rank),
        Cmd::Plan {
            json,
            record,
            explain_rank,
        } => dispatch_cmds::plan(&ctx, now.as_deref(), json, record, explain_rank),
        Cmd::Rank { lane, limit } => dispatch_cmds::rank(&ctx, now.as_deref(), lane.as_deref(), limit),
        Cmd::Queue { command } => ops_cmds::queue(&ctx, now.as_deref(), command),
        Cmd::Quota { command } => ops_cmds::quota(&ctx, now.as_deref(), command),
        Cmd::Account { command } => ops_cmds::account(&ctx, now.as_deref(), command),
        Cmd::Autopilot { command } => ops_cmds::autopilot(&ctx, now.as_deref(), command),
        Cmd::Train { command } => ops_cmds::train(&ctx, now.as_deref(), command),
        Cmd::Stage { command } => ops_cmds::stage(&ctx, now.as_deref(), command),
        Cmd::Worktree { command } => ops_cmds::worktree(&ctx, now.as_deref(), command),
        Cmd::Telegram { command } => match command {
            cli::TelegramCmd::Serve => telegram::serve(&ctx),
            cli::TelegramCmd::Once => telegram::once(&ctx),
            cli::TelegramCmd::Check => telegram::check(&ctx),
        },
        Cmd::Notify { check, text } => ops_cmds::notify(&ctx, now.as_deref(), check, text.as_deref()),
        Cmd::Unit { command } => ops_cmds::unit(&ctx, now.as_deref(), command),
        Cmd::Submit {
            kind,
            target,
            json_stdin,
        } => pipeline_cmds::submit(&ctx, now.as_deref(), &kind, &target, json_stdin),
        Cmd::Resolve {
            unit,
            outcome,
            note,
            list,
        } => pipeline_cmds::resolve(&ctx, now.as_deref(), unit.as_deref(), outcome.as_deref(), note.as_deref(), list),
        Cmd::Bench { since, markdown } => ops_cmds::bench(&ctx, now.as_deref(), since.as_deref(), markdown),
        Cmd::Stats { since, by, json, usage: true } => usage::run(&ctx, now.as_deref(), since.as_deref(), &by, json),
        Cmd::Stats { since, by, json, usage: false } => stats::run(&ctx, now.as_deref(), &stats::StatsOpts { since, by, json }),
        Cmd::Digest { since, weekly } => ops_cmds::digest(&ctx, now.as_deref(), since.as_deref(), weekly),
        Cmd::Backup { out_dir } => ops_cmds::backup(&ctx, now.as_deref(), &out_dir),
        Cmd::Doctor { json, command: None } => doctor::run(&ctx, now.as_deref(), json),
        Cmd::Doctor { json, command: Some(DoctorCmd::MigrateStuck { dry_run, apply, json: sub_json }) } => {
            stuck::run(&ctx, now.as_deref(), dry_run, apply, json || sub_json)
        }
        Cmd::Flow { command } => match command {
            FlowCmd::Status { db, json } => flow_cmd::status(&ctx, db.as_deref(), json),
        },
        Cmd::Prove { file, show, json } => prove_cmd::run(&ctx, file.as_deref(), show, json),
        Cmd::Sim {
            dir,
            scenario,
            keep,
            json,
        } => sim::run(&dir, &scenario, keep, json, now.as_deref()),
        Cmd::Run { once } => {
            let at = now.as_deref().map(|s| dispatch_cmds::parse_now(Some(s))).transpose()?;
            supervisor::run(&ctx, once, at)?;
            Ok(0)
        }
        Cmd::Stop { queue, drain } => supervisor::stop(&ctx, now.as_deref(), queue, drain),
        Cmd::SessionRun { id } => session_unit::session_run(&ctx, &id),
        Cmd::DelegateRelay { .. } | Cmd::AgentBudget { .. } => Ok(0),
        Cmd::Reload => supervisor::request(&ctx, now.as_deref(), "reload"),
        Cmd::Mcp(args) => mcp_cmds::run(&ctx, args, now.as_deref()),
        Cmd::Sandbox { command } => sandbox_cmds::run(&ctx, command),
    }
}
