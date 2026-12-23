pub mod args;
pub(crate) mod async_update;
pub mod cmd_bundle;
pub(crate) mod cmd_callgraph;
pub(crate) mod cmd_check;
pub(crate) mod cmd_diff;
pub(crate) mod cmd_duplicates;
pub(crate) mod cmd_eval;
pub(crate) mod cmd_gpu;
pub(crate) mod cmd_grep;
pub(crate) mod cmd_history;
pub(crate) mod cmd_impact;
pub(crate) mod cmd_implementations;
pub(crate) mod cmd_index;
pub(crate) mod cmd_mcp;
pub(crate) mod cmd_modules;
pub(crate) mod cmd_outline;
pub(crate) mod cmd_pattern;
pub(crate) mod cmd_search;
pub(crate) mod cmd_self_update;
pub(crate) mod cmd_show;
pub(crate) mod cmd_similar;
pub(crate) mod cmd_status;
pub(crate) mod cmd_subtypes;
pub(crate) mod cmd_tests_for;
pub(crate) mod cmd_trivial;
pub(crate) mod cmd_update;
pub(crate) mod cmd_usages;
pub(crate) mod cmd_watch;
pub mod common;
pub(crate) mod exit_code;
pub(crate) mod index_management;
pub mod output;
pub mod scope;
pub(crate) mod self_update_flow;
pub mod show_truncate;
pub(crate) mod stale_signal;
pub(crate) mod status_coverage;
pub mod trace;

use anyhow::{bail, Result};
use args::{Cli, Commands};

use common::{
    extract_jobs_hint, extract_path_hint, extract_workspace_flag, resolve_format, resolve_root,
    CmdCtx,
};

use crate::util::config;

/// Build the per-member [`config::CacheResolver`] for a `--workspace`
/// invocation (multi-repo Phase 2). Returns `Ok(None)` when no
/// `.vex-workspace.toml` is found (the command then emits the real error);
/// the caller falls back to the single-layout override.
///
/// - `shared_root` (embed/blob anchor) + `default` (members without an own
///   override) come from the workspace ROOT's resolved cache.
/// - `members` holds only members whose OWN `.vex.toml` sets
///   `cache_dir`/`local_cache`. Members without an own override fall through
///   to `default`, preserving shared-config behaviour.
/// - A hash-less `default` (workspace root sets `local_cache`) across >1
///   member would alias them into one dir → rejected here (narrowed form of
///   the pre-Phase-2 blanket bail).
fn build_workspace_resolver(
    start: &std::path::Path,
    cli_cache: Option<&std::path::Path>,
) -> Result<Option<config::CacheResolver>> {
    let Ok(ws) = crate::workspace::Workspace::find_and_load(start) else {
        return Ok(None);
    };
    let ws_cfg = config::load_config(ws.base())?;
    let default_rc = config::resolve_cache_root(cli_cache, &ws_cfg);
    if default_rc.skip_hash_subdir && ws.members.len() > 1 {
        bail!(
            "the workspace root resolves to a hash-less cache (local_cache / a \
             skip-hash cache_dir) — its {} members would all collide into one \
             index dir. Remove local_cache at the workspace root (per-member \
             local_cache is supported).",
            ws.members.len()
        );
    }
    let shared_root = default_rc.root.clone();

    let mut members: Vec<(std::path::PathBuf, config::ResolvedCache)> = Vec::new();
    for m in &ws.members {
        let member_cfg = config::load_config(&m.root)?;
        // Only the member's OWN .vex.toml counts (source_dir == m.root). An
        // ancestor's local_cache/cache_dir is shared config — it flows
        // through `default`, not a per-member skip-hash layout that would
        // alias siblings. The comparison is canonical-vs-canonical:
        // `load_config(&m.root)` is given the already-canonical member root
        // (workspace/mod.rs), and walk-up preserves canonicality, so
        // `source_dir` is canonical here — no /tmp→/private/tmp symlink miss.
        // An explicit `--config`/`$VEX_CONFIG` override is shared across the
        // whole workspace by construction — its `source_dir` (the config
        // file's own dir) could coincidentally equal a member root, so never
        // treat any member as owning it. Fall through to `default`.
        let owns_override = !config::override_active()
            && member_cfg.source_dir.as_deref() == Some(m.root.as_path())
            && (member_cfg.cache_dir.is_some() || member_cfg.local_cache == Some(true));
        if owns_override {
            members.push((
                m.root.clone(),
                config::resolve_cache_root(cli_cache, &member_cfg),
            ));
        }
    }
    Ok(Some(config::CacheResolver::workspace(
        shared_root,
        members,
        default_rc,
    )))
}

pub fn dispatch(cli: Cli) -> Result<std::process::ExitCode> {
    exit_code::finish(dispatch_inner(cli))
}

fn dispatch_inner(mut cli: Cli) -> Result<()> {
    // Install the `--config` / `$VEX_CONFIG` override (CLI > env) BEFORE any
    // `load_config` runs, so an explicit external config file replaces the
    // `.vex.toml` walk-up everywhere (main config + every workspace-member
    // load) without threading a flag through each call site.
    config::install_config_override(config::resolve_config_override(std::mem::take(
        &mut cli.config,
    )));

    // Load project config from .vex.toml — anchored to project root, not cwd
    let root_hint = extract_path_hint(&cli.command);
    let config_root = resolve_root(root_hint)?;
    let cfg = config::load_config(&config_root)?;
    let format = resolve_format(cli.format, &cfg);

    // Install the `--vcs` override once (CLI > env > config > detect, resolved
    // in `vcs::resolve`). `None` here means "no explicit kind" (auto). Mirrors
    // the cache-resolver install below so diff-scoping picks the backend
    // without threading a flag through every command.
    crate::vcs::install_override(cli.vcs.and_then(|v| v.to_forced_kind()));
    // Same shape for `--async-update`: install once here so the staleness
    // check can consult it without every command threading a flag through.
    async_update::install(cli.async_update);

    // Install the cache resolver (CLI > env > config > platform default).
    // Done once here so every config::index_path/index_dir call downstream
    // sees the resolved value without threading it through 60+ call sites.
    // Workspace mode (multi-repo Phase 2) installs a per-member resolver so a
    // member can keep its own cache_dir/local_cache; single-repo installs the
    // historical single-layout override.
    let resolved_cache = config::resolve_cache_root(cli.cache_dir.as_deref(), &cfg);
    let local_cache_active = resolved_cache.skip_hash_subdir;
    let workspace_resolver = if extract_workspace_flag(&cli.command) {
        build_workspace_resolver(&config_root, cli.cache_dir.as_deref())?
    } else {
        None
    };
    match workspace_resolver {
        // Workspace: per-member layouts + workspace-root anchor for embed/blob.
        Some(resolver) => config::install_cache_resolver(resolver),
        // Single-repo (or `--workspace` with no manifest — the command then
        // emits the real "no .vex-workspace.toml" error).
        None => config::set_cache_override(resolved_cache.root, resolved_cache.skip_hash_subdir),
    }

    // Configure the global rayon pool before any par_iter runs.
    //   * Indexing commands (Index/Update/Watch) always init — that is
    //     where the 80% default earns its keep on long runs.
    //   * Non-indexing commands only init when the user has an explicit
    //     setting (CLI/env/config). Otherwise we leave rayon at its lazy
    //     default so a fast `vex check` / `vex search` does not spawn
    //     parked worker threads it never uses.
    let jobs_cli = extract_jobs_hint(&cli.command);
    let is_indexing_cmd = matches!(
        cli.command,
        Commands::Index { .. } | Commands::Update { .. } | Commands::Watch { .. }
    );
    if is_indexing_cmd {
        config::init_rayon_pool(config::resolve_jobs(jobs_cli, &cfg));
    } else if let Some(n) = config::resolve_explicit_jobs(jobs_cli, &cfg) {
        config::init_rayon_pool(n);
    }

    // Threaded into every extracted cmd_* handler so the per-arm
    // signatures stay short and the dispatch table reads as
    // destructure-and-delegate. Architect MUST-FIX #3 from the S1 review.
    let ctx = CmdCtx {
        cfg: &cfg,
        format,
        excludes: &cfg.exclude,
        local_cache_active,
    };

    match cli.command {
        Commands::Index {
            path,
            semantic,
            no_semantic,
            drop_semantic,
            embedder,
            jobs,
            no_call_graph,
            no_bm25,
            no_pattern_index,
            no_clusters,
            no_wait,
            history,
            history_depth,
            gpu,
            no_gpu,
            device,
            workspace,
        } => cmd_index::index(
            &ctx,
            path,
            semantic,
            no_semantic,
            drop_semantic,
            embedder,
            jobs,
            no_call_graph,
            no_bm25,
            no_pattern_index,
            no_clusters,
            no_wait,
            history,
            history_depth,
            gpu,
            no_gpu,
            device,
            workspace,
        ),
        Commands::Search {
            query,
            limit,
            semantic,
            no_semantic,
            filter_path,
            kind,
            context_path,
            auto_update,
            no_stale_check,
            no_bm25,
            exact,
            code_only,
            exclude_generated,
            meta,
            why,
            scope,
            diff,
            workspace,
        } => cmd_search::search(
            &ctx,
            query,
            limit,
            semantic,
            no_semantic,
            filter_path,
            kind,
            context_path,
            auto_update,
            no_stale_check,
            no_bm25,
            exact,
            code_only,
            exclude_generated,
            meta,
            why,
            scope,
            diff,
            workspace,
        ),
        Commands::Impact {
            name,
            path,
            auto_update,
            no_stale_check,
            exclude_docs,
            depth,
            scope,
            workspace,
        } => cmd_impact::impact(
            &ctx,
            name,
            path,
            auto_update,
            no_stale_check,
            exclude_docs,
            depth,
            scope,
            workspace,
        ),
        Commands::Usages {
            name,
            limit,
            filter_path,
            auto_update,
            no_stale_check,
            strict,
            why,
            include_self,
            include_docs,
            scope,
            diff,
            workspace,
        } => cmd_usages::usages(
            &ctx,
            name,
            limit,
            filter_path,
            auto_update,
            no_stale_check,
            strict,
            why,
            include_self,
            include_docs,
            scope,
            diff,
            workspace,
        ),
        Commands::Pattern {
            pattern,
            lang,
            path,
            limit,
            why,
            scope,
            diff,
        } => cmd_pattern::pattern(&ctx, pattern, lang, path, limit, why, scope, diff),
        Commands::Update {
            path,
            semantic,
            no_semantic,
            embedder,
            jobs,
            no_call_graph,
            no_bm25,
            no_pattern_index,
            no_wait,
            history,
            no_history,
            gpu,
            no_gpu,
            device,
            workspace,
        } => cmd_update::update(
            &ctx,
            path,
            semantic,
            no_semantic,
            embedder,
            jobs,
            no_call_graph,
            no_bm25,
            no_pattern_index,
            no_wait,
            history,
            no_history,
            gpu,
            no_gpu,
            device,
            workspace,
        ),
        Commands::Outline { file, kind } => {
            cmd_outline::cmd_outline(&file, kind.as_deref(), &ctx.format)
        }
        Commands::Watch {
            path,
            semantic,
            no_semantic,
            embedder,
            jobs,
            no_call_graph,
            no_bm25,
            no_pattern_index,
            workspace,
        } => cmd_watch::watch(
            &ctx,
            path,
            semantic,
            no_semantic,
            embedder,
            jobs,
            no_call_graph,
            no_bm25,
            no_pattern_index,
            workspace,
        ),
        Commands::Show {
            symbols,
            limit,
            context,
            filter_path,
            kind,
            context_path,
            auto_update,
            no_stale_check,
            signature_only,
            head,
            no_body,
            collapsed,
            meta,
            scope,
        } => cmd_show::show(
            &ctx,
            symbols,
            limit,
            context,
            filter_path,
            kind,
            context_path,
            auto_update,
            no_stale_check,
            signature_only,
            head,
            no_body,
            collapsed,
            meta,
            scope,
        ),
        Commands::Status { path, coverage } => cmd_status::status(&ctx, path, coverage),
        Commands::Gpu { device, enable } => cmd_gpu::gpu(&ctx, device, enable),
        Commands::Grep {
            pattern,
            limit,
            filter_path,
            path,
            scope,
            diff,
            workspace,
            text,
        } => cmd_grep::grep(
            &ctx,
            pattern,
            limit,
            filter_path,
            path,
            scope,
            diff,
            workspace,
            text,
        ),
        Commands::Implementations {
            name,
            path,
            limit,
            auto_update,
            no_stale_check,
            scope,
            diff,
        } => cmd_implementations::implementations(
            &ctx,
            name,
            path,
            limit,
            auto_update,
            no_stale_check,
            scope,
            diff,
        ),
        Commands::Subtypes {
            name,
            path,
            limit,
            depth,
            auto_update,
            no_stale_check,
            scope,
            diff,
        } => cmd_subtypes::subtypes(
            &ctx,
            name,
            path,
            limit,
            depth,
            auto_update,
            no_stale_check,
            scope,
            diff,
        ),
        Commands::Modules {
            symbol,
            path,
            limit,
            min_size,
            members,
            sort,
            auto_update,
            no_stale_check,
            scope,
            workspace,
        } => cmd_modules::modules(
            &ctx,
            cmd_modules::ModulesArgs {
                symbol,
                path,
                limit,
                min_size,
                members,
                sort,
                auto_update,
                no_stale_check,
                scope,
                workspace,
            },
        ),
        Commands::Callers {
            name,
            path,
            limit,
            auto_update,
            no_stale_check,
            scope,
            diff,
            workspace,
        } => {
            let path_scope = scope::PathScope::from_scope_args(&scope)?;
            cmd_callgraph::cmd_callgraph(
                &ctx,
                &name,
                path,
                limit,
                true,
                auto_update,
                no_stale_check,
                true, // include_stdlib: irrelevant for callers (filter is callees-only)
                &path_scope,
                &diff,
                workspace,
            )
        }
        Commands::Callees {
            name,
            path,
            limit,
            auto_update,
            no_stale_check,
            include_stdlib,
            scope,
            diff,
            workspace,
        } => {
            let path_scope = scope::PathScope::from_scope_args(&scope)?;
            cmd_callgraph::cmd_callgraph(
                &ctx,
                &name,
                path,
                limit,
                false,
                auto_update,
                no_stale_check,
                include_stdlib,
                &path_scope,
                &diff,
                workspace,
            )
        }
        Commands::Diff {
            base,
            path,
            limit,
            scope,
        } => cmd_diff::diff(&ctx, base, path, limit, scope),
        Commands::Paths {
            from,
            to,
            max_hops,
            max_paths,
            path,
            auto_update,
            no_stale_check,
            scope,
        } => cmd_callgraph::paths(
            &ctx,
            from,
            to,
            max_hops,
            max_paths,
            path,
            auto_update,
            no_stale_check,
            scope,
        ),
        Commands::Reachable {
            target,
            max_hops,
            limit,
            path,
            auto_update,
            no_stale_check,
            scope,
            workspace,
        } => cmd_callgraph::reachable(
            &ctx,
            target,
            max_hops,
            limit,
            path,
            auto_update,
            no_stale_check,
            scope,
            workspace,
        ),
        Commands::TestsFor {
            target,
            max_hops,
            limit,
            path,
            auto_update,
            no_stale_check,
            test_pattern,
            include_fixtures,
            scope,
        } => cmd_tests_for::tests_for(
            &ctx,
            target,
            max_hops,
            limit,
            path,
            auto_update,
            no_stale_check,
            test_pattern,
            include_fixtures,
            scope,
        ),
        Commands::Check {
            names,
            path,
            auto_update,
            no_stale_check,
            workspace,
        } => cmd_check::check(&ctx, names, path, auto_update, no_stale_check, workspace),

        Commands::Similar {
            name,
            path,
            limit,
            threshold,
            filter_path,
            explain,
            auto_update,
            no_stale_check,
            why,
            scope,
            diff,
        } => cmd_similar::similar(
            &ctx,
            name,
            path,
            limit,
            threshold,
            filter_path,
            explain,
            auto_update,
            no_stale_check,
            why,
            scope,
            diff,
        ),
        Commands::Duplicates {
            path,
            threshold,
            limit,
            min_body_lines,
            filter_path,
            explain,
            auto_update,
            no_stale_check,
            why,
            scope,
            diff,
        } => cmd_duplicates::duplicates(
            &ctx,
            path,
            threshold,
            limit,
            min_body_lines,
            filter_path,
            explain,
            auto_update,
            no_stale_check,
            why,
            scope,
            diff,
        ),

        Commands::Completions { shell } => cmd_trivial::completions(shell),
        Commands::Init {
            agents_md,
            agents_md_only,
        } => cmd_trivial::init(agents_md, agents_md_only),
        Commands::Capabilities => cmd_trivial::capabilities(),

        Commands::History {
            symbol,
            path,
            depth,
            branch,
            limit,
            no_index,
            since,
            until,
            author,
            kind,
            diff,
            exact_presence,
            exact_presence_max_commits,
        } => cmd_history::history(
            &ctx,
            cmd_history::HistoryArgs {
                symbol,
                path,
                depth,
                branch,
                limit,
                no_index,
                since,
                until,
                author,
                kind,
                diff,
                exact_presence,
                exact_presence_max_commits,
            },
        ),

        Commands::Mcp { action } => match action {
            args::McpAction::Install {
                agent,
                server_name,
                binary_path,
                project_root,
                dry_run,
                force,
            } => cmd_mcp::install(
                &agent,
                server_name,
                binary_path,
                project_root,
                dry_run,
                force,
            ),
            args::McpAction::Uninstall { agent, server_name } => {
                cmd_mcp::uninstall(&agent, server_name)
            }
            args::McpAction::List { agent } => cmd_mcp::list(agent.as_deref()),
        },

        Commands::Eval {
            bench,
            min_ndcg,
            path,
            json,
        } => cmd_eval::cmd_eval(&ctx, path, bench, min_ndcg, json),

        Commands::Bundle {
            mode,
            symbol,
            base,
            depth,
            path_glob,
            top_n,
            directory_tree_only,
            directory_tree_top,
            callers_max,
            callees_max,
            similar_max,
            tests_max,
            path,
            auto_update,
            no_stale_check,
            scope,
        } => cmd_bundle::bundle(
            &ctx,
            mode,
            symbol,
            base,
            depth,
            path_glob,
            top_n,
            directory_tree_only,
            directory_tree_top,
            callers_max,
            callees_max,
            similar_max,
            tests_max,
            path,
            auto_update,
            no_stale_check,
            scope,
        ),

        Commands::SelfUpdate { check, yes } => {
            // Named at the call site so a future refactor cannot silently
            // swap the two boolean positional args.
            cmd_self_update::cmd_self_update(/*check_only=*/ check, /*no_confirm=*/ yes)
        }
    }
}
