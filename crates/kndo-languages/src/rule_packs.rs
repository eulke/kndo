//! Built-in declarative framework `RulePack` Store, composition engine, and stack auto-detection.
//!
//! All packs are pure declarative data (`RulePack`), live strictly in `kndo-languages`
//! (never in the language-agnostic core crates), and compose cleanly via `extends = [...]`.

use kndo_model::{Rule, RuleEffect, RulePack, RuleTrigger, UnitSpec};
use smol_str::SmolStr;
use std::collections::{HashMap, HashSet};

/// Metadata summary of a built-in pack in the store (used by `kndo packs` and `kndo_packs` MCP).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PackSummary {
    pub name: SmolStr,
    pub ecosystem: SmolStr,
    pub description: SmolStr,
    pub extends: Vec<SmolStr>,
    pub rule_count: usize,
}

/// All built-in preset names accepted by `by_name` and `kndo.toml`'s `presets = [...]`.
pub const AVAILABLE: &[&str] = &[
    // JS / TS
    "react",
    "nextjs",
    "vite",
    "vitest",
    "jest",
    "playwright",
    "storybook",
    "vue",
    "nuxt",
    "svelte",
    "angular",
    "nestjs",
    "express",
    "prisma",
    "astro",
    // Python
    "fastapi",
    "flask",
    "django",
    "pytest",
    "celery",
    "pydantic",
    // JVM (Java & Kotlin)
    "spring",
    "ktor",
    "quarkus",
    "junit",
    "android",
    // Rust
    "axum",
    "actix",
    "tokio",
    "clap",
    "serde",
    // Go
    "gin",
    "cobra",
    "grpc",
    // Swift
    "swiftui",
    "uikit",
];

/// Return the full built-in RulePack Store catalog in deterministic order.
pub fn catalog() -> Vec<PackSummary> {
    AVAILABLE
        .iter()
        .filter_map(|name| by_name(name))
        .map(|p| PackSummary {
            name: p.name,
            ecosystem: p
                .ecosystem
                .unwrap_or_else(|| SmolStr::new_static("generic")),
            description: p.description.unwrap_or_default(),
            extends: p.extends,
            rule_count: p.rules.len(),
        })
        .collect()
}

/// Look up a built-in framework `RulePack` by case-insensitive preset name or common alias.
pub fn by_name(name: &str) -> Option<RulePack> {
    match name.trim().to_ascii_lowercase().as_str() {
        "react" => Some(react()),
        "nextjs" | "next" => Some(nextjs()),
        "vite" => Some(vite()),
        "vitest" => Some(vitest()),
        "jest" => Some(jest()),
        "playwright" => Some(playwright()),
        "storybook" => Some(storybook()),
        "vue" | "vuejs" => Some(vue()),
        "nuxt" | "nuxtjs" => Some(nuxt()),
        "svelte" | "sveltekit" => Some(svelte()),
        "angular" => Some(angular()),
        "nestjs" | "nest" => Some(nestjs()),
        "express" | "expressjs" => Some(express()),
        "prisma" => Some(prisma()),
        "astro" => Some(astro()),
        "fastapi" => Some(fastapi()),
        "flask" => Some(flask()),
        "django" => Some(django()),
        "pytest" => Some(pytest()),
        "celery" => Some(celery()),
        "pydantic" => Some(pydantic()),
        "spring" | "spring-boot" => Some(spring()),
        "ktor" => Some(ktor()),
        "quarkus" => Some(quarkus()),
        "junit" | "junit5" => Some(junit()),
        "android" | "jetpack-compose" => Some(android()),
        "axum" => Some(axum()),
        "actix" | "actix-web" => Some(actix()),
        "tokio" => Some(tokio()),
        "clap" => Some(clap()),
        "serde" => Some(serde()),
        "gin" => Some(gin()),
        "cobra" => Some(cobra()),
        "grpc" | "protobuf" => Some(grpc()),
        "swiftui" => Some(swiftui()),
        "uikit" => Some(uikit()),
        _ => None,
    }
}

/// Recursively resolve `RulePack::extends` across both user-provided packs and the built-in store.
///
/// Guarantees:
/// - Parents are emitted before children (deterministic topological DFS order).
/// - Diamond dependencies (`A -> B, C`, `B -> D`, `C -> D`) emit `D` only once.
/// - Cycles (`A -> B -> A`) terminate cleanly without infinite recursion.
pub fn expand_packs(packs: Vec<RulePack>) -> Vec<RulePack> {
    let mut user_by_name: HashMap<String, RulePack> = HashMap::new();
    for p in &packs {
        user_by_name.insert(p.name.to_ascii_lowercase(), p.clone());
    }

    let mut out = Vec::new();
    let mut visited: HashSet<String> = HashSet::new();
    let mut active: HashSet<String> = HashSet::new();

    fn visit(
        pack: RulePack,
        user_by_name: &HashMap<String, RulePack>,
        visited: &mut HashSet<String>,
        active: &mut HashSet<String>,
        out: &mut Vec<RulePack>,
    ) {
        let key = pack.name.to_ascii_lowercase();
        if visited.contains(&key) || active.contains(&key) {
            return;
        }
        active.insert(key.clone());
        for parent_name in &pack.extends {
            let pkey = parent_name.to_ascii_lowercase();
            if visited.contains(&pkey) || active.contains(&pkey) {
                continue;
            }
            if let Some(parent) = user_by_name
                .get(&pkey)
                .cloned()
                .or_else(|| by_name(parent_name.as_str()))
            {
                visit(parent, user_by_name, visited, active, out);
            }
        }
        active.remove(&key);
        visited.insert(key);
        out.push(pack);
    }

    for pack in packs {
        visit(pack, &user_by_name, &mut visited, &mut active, &mut out);
    }
    out
}

/// Detection signal and human-readable rationale for one built-in framework preset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresetSignal {
    pub name: &'static str,
    pub ecosystem: &'static str,
    pub detected: bool,
    pub reason: String,
}

/// Evaluate all built-in framework presets against workspace manifests, tool invocations,
/// and external imports, returning both matched and unmatched presets with rationales.
pub fn detect_preset_signals(
    units: &[UnitSpec],
    external_imports: &HashSet<SmolStr>,
) -> Vec<PresetSignal> {
    let mut dep_tokens: HashSet<String> = HashSet::new();
    let mut tool_tokens: HashSet<String> = HashSet::new();
    let mut import_tokens: HashSet<String> = HashSet::new();

    for u in units {
        for dep in &u.dependencies {
            dep_tokens.insert(dep.name.to_ascii_lowercase());
            for alias in &dep.import_names {
                dep_tokens.insert(alias.to_ascii_lowercase());
            }
        }
        for tool in &u.tool_invocations {
            tool_tokens.insert(tool.to_ascii_lowercase());
        }
    }
    for imp in external_imports {
        import_tokens.insert(imp.to_ascii_lowercase());
    }

    let mut tokens: HashSet<String> = HashSet::new();
    tokens.extend(dep_tokens.iter().cloned());
    tokens.extend(tool_tokens.iter().cloned());
    tokens.extend(import_tokens.iter().cloned());

    let has_exact = |name: &str| tokens.contains(name);
    let has_prefix = |prefix: &str| tokens.iter().any(|t| t.starts_with(prefix));

    let explain_exact = |candidates: &[&str]| -> String {
        for &c in candidates {
            if dep_tokens.contains(c) {
                return format!("manifest dependency `{c}` present");
            }
            if tool_tokens.contains(c) {
                return format!("tool invocation `{c}` present");
            }
            if import_tokens.contains(c) {
                return format!("external import `{c}` present");
            }
        }
        "detected from project signals".to_string()
    };

    let explain_prefix = |prefixes: &[&str]| -> String {
        for &p in prefixes {
            if let Some(tok) = dep_tokens.iter().find(|t| t.starts_with(p)) {
                return format!("manifest dependency `{tok}` present");
            }
            if let Some(tok) = tool_tokens.iter().find(|t| t.starts_with(p)) {
                return format!("tool invocation `{tok}` present");
            }
            if let Some(tok) = import_tokens.iter().find(|t| t.starts_with(p)) {
                return format!("external import `{tok}` present");
            }
        }
        "detected from project signals".to_string()
    };

    let mk_exact =
        |name: &'static str, ecosystem: &'static str, matched: bool, candidates: &[&str]| {
            let reason = if matched {
                explain_exact(candidates)
            } else {
                "not detected (enable later in kndo.toml)".to_string()
            };
            PresetSignal {
                name,
                ecosystem,
                detected: matched,
                reason,
            }
        };
    let mk_prefix =
        |name: &'static str, ecosystem: &'static str, matched: bool, prefixes: &[&str]| {
            let reason = if matched {
                explain_prefix(prefixes)
            } else {
                "not detected (enable later in kndo.toml)".to_string()
            };
            PresetSignal {
                name,
                ecosystem,
                detected: matched,
                reason,
            }
        };

    let sb_matched = has_exact("storybook") || has_prefix("@storybook/");
    let sb_signal = PresetSignal {
        name: "storybook",
        ecosystem: "npm",
        detected: sb_matched,
        reason: if !sb_matched {
            "not detected (enable later in kndo.toml)".to_string()
        } else if has_exact("storybook") {
            explain_exact(&["storybook"])
        } else {
            explain_prefix(&["@storybook/"])
        },
    };

    vec![
        // JS / TS
        mk_exact("nextjs", "npm", has_exact("next"), &["next"]),
        mk_exact(
            "react",
            "npm",
            !has_exact("next") && (has_exact("react") || has_exact("react-dom")),
            &["react", "react-dom"],
        ),
        mk_exact("vite", "npm", has_exact("vite"), &["vite"]),
        mk_exact("vitest", "npm", has_exact("vitest"), &["vitest"]),
        mk_exact(
            "jest",
            "npm",
            has_exact("jest") || has_exact("ts-jest"),
            &["jest", "ts-jest"],
        ),
        mk_exact(
            "playwright",
            "npm",
            has_exact("@playwright/test") || has_exact("playwright"),
            &["@playwright/test", "playwright"],
        ),
        sb_signal,
        mk_exact("nuxt", "npm", has_exact("nuxt"), &["nuxt"]),
        mk_exact(
            "vue",
            "npm",
            !has_exact("nuxt") && has_exact("vue"),
            &["vue"],
        ),
        mk_exact(
            "svelte",
            "npm",
            has_exact("svelte") || has_exact("@sveltejs/kit"),
            &["svelte", "@sveltejs/kit"],
        ),
        mk_exact(
            "angular",
            "npm",
            has_exact("@angular/core"),
            &["@angular/core"],
        ),
        mk_exact(
            "nestjs",
            "npm",
            has_exact("@nestjs/core") || has_exact("@nestjs/common"),
            &["@nestjs/core", "@nestjs/common"],
        ),
        mk_exact("express", "npm", has_exact("express"), &["express"]),
        mk_exact(
            "prisma",
            "npm",
            has_exact("prisma") || has_exact("@prisma/client"),
            &["prisma", "@prisma/client"],
        ),
        mk_exact("astro", "npm", has_exact("astro"), &["astro"]),
        // Python
        mk_exact("fastapi", "python", has_exact("fastapi"), &["fastapi"]),
        mk_exact("flask", "python", has_exact("flask"), &["flask"]),
        mk_exact(
            "django",
            "python",
            has_exact("django") || has_exact("djangorestframework"),
            &["django", "djangorestframework"],
        ),
        mk_exact("pytest", "python", has_exact("pytest"), &["pytest"]),
        mk_exact("celery", "python", has_exact("celery"), &["celery"]),
        mk_exact("pydantic", "python", has_exact("pydantic"), &["pydantic"]),
        // JVM
        mk_prefix(
            "spring",
            "jvm",
            has_prefix("org.springframework"),
            &["org.springframework"],
        ),
        mk_prefix("ktor", "jvm", has_prefix("io.ktor"), &["io.ktor"]),
        mk_prefix("quarkus", "jvm", has_prefix("io.quarkus"), &["io.quarkus"]),
        mk_prefix(
            "junit",
            "jvm",
            has_prefix("org.junit") || has_prefix("junit:"),
            &["org.junit", "junit:"],
        ),
        mk_prefix(
            "android",
            "jvm",
            has_prefix("androidx.") || has_prefix("com.android."),
            &["androidx.", "com.android."],
        ),
        // Rust
        mk_exact("axum", "cargo", has_exact("axum"), &["axum"]),
        mk_exact(
            "actix",
            "cargo",
            has_exact("actix-web") || has_exact("actix_web"),
            &["actix-web", "actix_web"],
        ),
        mk_exact(
            "tokio",
            "cargo",
            !has_exact("axum") && has_exact("tokio"),
            &["tokio"],
        ),
        mk_exact("clap", "cargo", has_exact("clap"), &["clap"]),
        mk_exact("serde", "cargo", has_exact("serde"), &["serde"]),
        // Go
        mk_exact(
            "gin",
            "go",
            has_exact("github.com/gin-gonic/gin"),
            &["github.com/gin-gonic/gin"],
        ),
        mk_exact(
            "cobra",
            "go",
            has_exact("github.com/spf13/cobra"),
            &["github.com/spf13/cobra"],
        ),
        mk_exact(
            "grpc",
            "go",
            has_exact("google.golang.org/grpc"),
            &["google.golang.org/grpc"],
        ),
        // Swift
        mk_exact("swiftui", "swift", has_exact("swiftui"), &["swiftui"]),
        mk_exact("uikit", "swift", has_exact("uikit"), &["uikit"]),
    ]
}

/// Auto-detect recommended built-in presets from manifest dependencies, tool invocations,
/// and external imports present in a workspace.
pub fn detect_recommended_presets(
    units: &[UnitSpec],
    external_imports: &HashSet<SmolStr>,
) -> Vec<&'static str> {
    detect_preset_signals(units, external_imports)
        .into_iter()
        .filter(|s| s.detected)
        .map(|s| s.name)
        .collect()
}

// --- Rule builder helpers ---

fn pack(
    name: &'static str,
    ecosystem: &'static str,
    description: &'static str,
    extends: &[&'static str],
    rules: Vec<Rule>,
) -> RulePack {
    RulePack {
        name: SmolStr::new_static(name),
        description: Some(SmolStr::new_static(description)),
        ecosystem: Some(SmolStr::new_static(ecosystem)),
        extends: extends.iter().map(|&s| SmolStr::new_static(s)).collect(),
        rules,
    }
}

fn marker_root(id: &'static str, pattern: &'static str) -> Rule {
    Rule {
        id: SmolStr::new_static(id),
        trigger: RuleTrigger::Marker(SmolStr::new_static(pattern)),
        effect: RuleEffect::ProductionRoot,
    }
}

fn marker_test(id: &'static str, pattern: &'static str) -> Rule {
    Rule {
        id: SmolStr::new_static(id),
        trigger: RuleTrigger::Marker(SmolStr::new_static(pattern)),
        effect: RuleEffect::TestRoot,
    }
}

fn marker_witness(id: &'static str, pattern: &'static str) -> Rule {
    Rule {
        id: SmolStr::new_static(id),
        trigger: RuleTrigger::Marker(SmolStr::new_static(pattern)),
        effect: RuleEffect::Witness,
    }
}

fn name_root(id: &'static str, pattern: &'static str) -> Rule {
    Rule {
        id: SmolStr::new_static(id),
        trigger: RuleTrigger::Name {
            pattern: SmolStr::new_static(pattern),
            test_files_only: false,
        },
        effect: RuleEffect::ProductionRoot,
    }
}

fn file_root(id: &'static str, pattern: &'static str) -> Rule {
    Rule {
        id: SmolStr::new_static(id),
        trigger: RuleTrigger::FilePath(SmolStr::new_static(pattern)),
        effect: RuleEffect::ProductionRoot,
    }
}

fn file_tooling(id: &'static str, pattern: &'static str) -> Rule {
    Rule {
        id: SmolStr::new_static(id),
        trigger: RuleTrigger::FilePath(SmolStr::new_static(pattern)),
        effect: RuleEffect::ToolingRoot,
    }
}

fn file_test(id: &'static str, pattern: &'static str) -> Rule {
    Rule {
        id: SmolStr::new_static(id),
        trigger: RuleTrigger::FilePath(SmolStr::new_static(pattern)),
        effect: RuleEffect::TestRoot,
    }
}

fn inherits_witness(id: &'static str, base: &'static str, member: Option<&'static str>) -> Rule {
    Rule {
        id: SmolStr::new_static(id),
        trigger: RuleTrigger::InheritsFrom {
            base: SmolStr::new_static(base),
            member: member.map(SmolStr::new_static),
        },
        effect: RuleEffect::Witness,
    }
}

fn inherits_root(id: &'static str, base: &'static str) -> Rule {
    Rule {
        id: SmolStr::new_static(id),
        trigger: RuleTrigger::InheritsFrom {
            base: SmolStr::new_static(base),
            member: None,
        },
        effect: RuleEffect::ProductionRoot,
    }
}

// --- JS / TS Packs ---

pub fn react() -> RulePack {
    pack(
        "react",
        "npm",
        "React class lifecycle methods and error boundaries",
        &[],
        vec![
            inherits_witness("react:render", "Component", Some("render")),
            inherits_witness("react:mount", "Component", Some("componentDidMount")),
            inherits_witness("react:update", "Component", Some("componentDidUpdate")),
            inherits_witness("react:unmount", "Component", Some("componentWillUnmount")),
            inherits_witness("react:catch", "Component", Some("componentDidCatch")),
            inherits_witness(
                "react:error-state",
                "Component",
                Some("getDerivedStateFromError"),
            ),
            inherits_witness("react:pure-render", "PureComponent", Some("render")),
        ],
    )
}

pub fn nextjs() -> RulePack {
    pack(
        "nextjs",
        "npm",
        "Next.js App Router, Pages Router, middleware, route handlers, and loaders",
        &["react"],
        vec![
            file_root("nextjs:app-page", "*app/*page.*"),
            file_root("nextjs:app-layout", "*app/*layout.*"),
            file_root("nextjs:app-route", "*app/*route.*"),
            file_root("nextjs:app-loading", "*app/*loading.*"),
            file_root("nextjs:app-error", "*app/*error.*"),
            file_root("nextjs:app-not-found", "*app/*not-found.*"),
            file_root("nextjs:pages-dir", "*pages/*"),
            file_root("nextjs:middleware-file", "*middleware.*"),
            file_tooling("nextjs:config", "*next.config.*"),
            name_root("nextjs:get", "GET"),
            name_root("nextjs:post", "POST"),
            name_root("nextjs:put", "PUT"),
            name_root("nextjs:patch", "PATCH"),
            name_root("nextjs:delete", "DELETE"),
            name_root("nextjs:head", "HEAD"),
            name_root("nextjs:options", "OPTIONS"),
            name_root("nextjs:middleware", "middleware"),
            name_root("nextjs:generate-metadata", "generateMetadata"),
            name_root("nextjs:generate-static-params", "generateStaticParams"),
            name_root("nextjs:get-server-side-props", "getServerSideProps"),
            name_root("nextjs:get-static-props", "getStaticProps"),
            name_root("nextjs:get-static-paths", "getStaticPaths"),
        ],
    )
}

pub fn vite() -> RulePack {
    pack(
        "vite",
        "npm",
        "Vite config files and ambient environment declarations",
        &[],
        vec![
            file_tooling("vite:config", "*vite.config.*"),
            file_tooling("vite:env-dts", "*vite-env.d.ts"),
        ],
    )
}

pub fn vitest() -> RulePack {
    pack(
        "vitest",
        "npm",
        "Vitest configuration, workspace, and benchmark files",
        &[],
        vec![
            file_tooling("vitest:config", "*vitest.config.*"),
            file_tooling("vitest:workspace", "*vitest.workspace.*"),
            file_test("vitest:bench", "*.bench.*"),
        ],
    )
}

pub fn jest() -> RulePack {
    pack(
        "jest",
        "npm",
        "Jest configuration and test setup files",
        &[],
        vec![
            file_tooling("jest:config", "*jest.config.*"),
            file_test("jest:setup", "*jest.setup.*"),
        ],
    )
}

pub fn playwright() -> RulePack {
    pack(
        "playwright",
        "npm",
        "Playwright configuration and end-to-end test specs",
        &[],
        vec![
            file_tooling("playwright:config", "*playwright.config.*"),
            file_test("playwright:e2e", "*.e2e.*"),
        ],
    )
}

pub fn storybook() -> RulePack {
    pack(
        "storybook",
        "npm",
        "Storybook story files and .storybook configuration",
        &[],
        vec![
            file_tooling("storybook:stories", "*.stories.*"),
            file_tooling("storybook:config", "*.storybook/*"),
        ],
    )
}

pub fn vue() -> RulePack {
    pack(
        "vue",
        "npm",
        "Vue component lifecycle and plugin conventions",
        &[],
        vec![file_tooling("vue:config", "*vue.config.*")],
    )
}

pub fn nuxt() -> RulePack {
    pack(
        "nuxt",
        "npm",
        "Nuxt file-based pages, layouts, composables, and server API routes",
        &["vue"],
        vec![
            file_tooling("nuxt:config", "*nuxt.config.*"),
            file_root("nuxt:pages", "*pages/*"),
            file_root("nuxt:layouts", "*layouts/*"),
            file_root("nuxt:composables", "*composables/*"),
            file_root("nuxt:server-api", "*server/api/*"),
            file_root("nuxt:middleware", "*middleware/*"),
            file_root("nuxt:plugins", "*plugins/*"),
        ],
    )
}

pub fn svelte() -> RulePack {
    pack(
        "svelte",
        "npm",
        "SvelteKit route modules (+page, +layout, +server, hooks) and config",
        &[],
        vec![
            file_tooling("svelte:config", "*svelte.config.*"),
            file_root("svelte:page", "*+page.*"),
            file_root("svelte:layout", "*+layout.*"),
            file_root("svelte:server", "*+server.*"),
            file_root("svelte:error", "*+error.*"),
            file_root("svelte:hooks", "*hooks.*"),
            name_root("svelte:load", "load"),
            name_root("svelte:actions", "actions"),
        ],
    )
}

pub fn angular() -> RulePack {
    pack(
        "angular",
        "npm",
        "Angular decorators (@Component, @Injectable, @NgModule) and lifecycle hooks",
        &[],
        vec![
            marker_root("angular:component", "*Component*"),
            marker_root("angular:injectable", "*Injectable*"),
            marker_root("angular:ng-module", "*NgModule*"),
            marker_root("angular:directive", "*Directive*"),
            marker_root("angular:pipe", "*Pipe*"),
            inherits_witness("angular:on-init", "OnInit", Some("ngOnInit")),
            inherits_witness("angular:on-destroy", "OnDestroy", Some("ngOnDestroy")),
            inherits_witness("angular:on-changes", "OnChanges", Some("ngOnChanges")),
            inherits_witness(
                "angular:after-view-init",
                "AfterViewInit",
                Some("ngAfterViewInit"),
            ),
        ],
    )
}

pub fn nestjs() -> RulePack {
    pack(
        "nestjs",
        "npm",
        "NestJS modules, controllers, providers, route decorators, and lifecycle hooks",
        &[],
        vec![
            marker_root("nestjs:module", "*Module*"),
            marker_root("nestjs:controller", "*Controller*"),
            marker_root("nestjs:injectable", "*Injectable*"),
            marker_root("nestjs:get", "*Get*"),
            marker_root("nestjs:post", "*Post*"),
            marker_root("nestjs:put", "*Put*"),
            marker_root("nestjs:patch", "*Patch*"),
            marker_root("nestjs:delete", "*Delete*"),
            marker_root("nestjs:resolver", "*Resolver*"),
            marker_root("nestjs:query", "*Query*"),
            marker_root("nestjs:mutation", "*Mutation*"),
            inherits_witness("nestjs:module-init", "OnModuleInit", Some("onModuleInit")),
            inherits_witness(
                "nestjs:module-destroy",
                "OnModuleDestroy",
                Some("onModuleDestroy"),
            ),
        ],
    )
}

pub fn express() -> RulePack {
    pack(
        "express",
        "npm",
        "Express server entrypoint conventions",
        &[],
        vec![
            file_root("express:server", "*server.*"),
            file_root("express:app", "*app.*"),
        ],
    )
}

pub fn prisma() -> RulePack {
    pack(
        "prisma",
        "npm",
        "Prisma seed scripts and configuration files",
        &[],
        vec![
            file_tooling("prisma:seed", "*prisma/seed.*"),
            file_tooling("prisma:config", "*prisma.config.*"),
        ],
    )
}

pub fn astro() -> RulePack {
    pack(
        "astro",
        "npm",
        "Astro configuration, pages, and content collections",
        &[],
        vec![
            file_tooling("astro:config", "*astro.config.*"),
            file_root("astro:pages", "*src/pages/*"),
            file_root("astro:content-config", "*src/content/config.*"),
        ],
    )
}

// --- Python Packs ---

pub fn fastapi() -> RulePack {
    pack(
        "fastapi",
        "python",
        "FastAPI route decorators, lifespan hooks, and Pydantic validators",
        &["pydantic"],
        vec![
            marker_root("fastapi:app-route", "app.*"),
            marker_root("fastapi:router-route", "router.*"),
            marker_root("fastapi:lifespan", "*asynccontextmanager"),
        ],
    )
}

pub fn flask() -> RulePack {
    pack(
        "flask",
        "python",
        "Flask app/blueprint route, errorhandler, and CLI decorators",
        &[],
        vec![
            marker_root("flask:app-route", "app.*"),
            marker_root("flask:bp-route", "bp.*"),
            marker_root("flask:blueprint-route", "blueprint.*"),
            marker_root("flask:cli", "*cli.command"),
        ],
    )
}

pub fn django() -> RulePack {
    pack(
        "django",
        "python",
        "Django views, models, serializers, admin, signals, migrations, and URL tables",
        &[],
        vec![
            inherits_root("django:view", "*View"),
            inherits_root("django:model", "*Model"),
            inherits_root("django:serializer", "*Serializer"),
            inherits_root("django:admin", "*Admin"),
            inherits_root("django:app-config", "AppConfig"),
            name_root("django:urlpatterns", "urlpatterns"),
            marker_root("django:receiver", "*receiver"),
            marker_root("django:register", "*register"),
            file_root("django:urls", "*urls.py"),
            file_root("django:admin-file", "*admin.py"),
            file_root("django:wsgi", "*wsgi.py"),
            file_root("django:asgi", "*asgi.py"),
            file_root("django:manage", "*manage.py"),
            file_tooling("django:migrations", "*migrations/*"),
        ],
    )
}

pub fn pytest() -> RulePack {
    pack(
        "pytest",
        "python",
        "Pytest conftest modules, fixtures, and mark decorators",
        &[],
        vec![
            file_test("pytest:conftest", "*conftest.py"),
            marker_test("pytest:fixture", "*fixture*"),
            marker_test("pytest:mark", "*pytest.mark*"),
        ],
    )
}

pub fn celery() -> RulePack {
    pack(
        "celery",
        "python",
        "Celery task and signal decorators",
        &[],
        vec![
            marker_root("celery:shared-task", "*shared_task*"),
            marker_root("celery:task", "*task*"),
        ],
    )
}

pub fn pydantic() -> RulePack {
    pack(
        "pydantic",
        "python",
        "Pydantic model/field validators, computed fields, and model_config",
        &[],
        vec![
            marker_witness("pydantic:validator", "*validator*"),
            marker_witness("pydantic:computed-field", "*computed_field*"),
            inherits_witness("pydantic:model-config", "BaseModel", Some("model_config")),
        ],
    )
}

// --- JVM (Java & Kotlin) Packs ---

pub fn spring() -> RulePack {
    pack(
        "spring",
        "jvm",
        "Spring / Spring Boot DI beans, web controllers, scheduling, and JPA entities",
        &[],
        vec![
            marker_root("spring:application", "*SpringBootApplication"),
            marker_root("spring:controller", "*Controller"),
            marker_root("spring:rest-controller", "*RestController"),
            marker_root("spring:service", "*Service"),
            marker_root("spring:repository", "*Repository"),
            marker_root("spring:component", "*Component"),
            marker_root("spring:configuration", "*Configuration"),
            marker_root("spring:bean", "*Bean"),
            marker_root("spring:request-mapping", "*Mapping"),
            marker_root("spring:scheduled", "*Scheduled"),
            marker_root("spring:event-listener", "*EventListener"),
            marker_root("spring:exception-handler", "*ExceptionHandler"),
            marker_root("spring:entity", "*Entity"),
        ],
    )
}

pub fn ktor() -> RulePack {
    pack(
        "ktor",
        "jvm",
        "Ktor application modules and Kotlinx Serialization entry types",
        &[],
        vec![
            name_root("ktor:module", "module"),
            marker_root("ktor:serializable", "*Serializable"),
        ],
    )
}

pub fn quarkus() -> RulePack {
    pack(
        "quarkus",
        "jvm",
        "Quarkus CDI scopes, JAX-RS endpoints, and lifecycle hooks",
        &[],
        vec![
            marker_root("quarkus:app-scoped", "*ApplicationScoped"),
            marker_root("quarkus:req-scoped", "*RequestScoped"),
            marker_root("quarkus:singleton", "*Singleton"),
            marker_root("quarkus:path", "*Path"),
            marker_root("quarkus:get", "*GET"),
            marker_root("quarkus:post", "*POST"),
            marker_root("quarkus:put", "*PUT"),
            marker_root("quarkus:delete", "*DELETE"),
            marker_root("quarkus:scheduled", "*Scheduled"),
            marker_root("quarkus:startup", "*Startup"),
        ],
    )
}

pub fn junit() -> RulePack {
    pack(
        "junit",
        "jvm",
        "JUnit 4/5 test methods, parameterized tests, and lifecycle hooks",
        &[],
        vec![
            marker_test("junit:test", "*Test"),
            marker_test("junit:parameterized", "*ParameterizedTest"),
            marker_test("junit:repeated", "*RepeatedTest"),
            marker_test("junit:before-each", "*BeforeEach"),
            marker_test("junit:after-each", "*AfterEach"),
            marker_test("junit:before-all", "*BeforeAll"),
            marker_test("junit:after-all", "*AfterAll"),
            marker_test("junit:before", "*Before"),
            marker_test("junit:after", "*After"),
        ],
    )
}

pub fn android() -> RulePack {
    pack(
        "android",
        "jvm",
        "Android Activity/Fragment/ViewModel lifecycle, Hilt DI, and Jetpack Compose",
        &[],
        vec![
            inherits_witness("android:activity-create", "*Activity", Some("onCreate")),
            inherits_witness("android:activity-start", "*Activity", Some("onStart")),
            inherits_witness("android:activity-resume", "*Activity", Some("onResume")),
            inherits_witness("android:activity-pause", "*Activity", Some("onPause")),
            inherits_witness("android:activity-stop", "*Activity", Some("onStop")),
            inherits_witness("android:activity-destroy", "*Activity", Some("onDestroy")),
            inherits_witness("android:fragment-create", "*Fragment", Some("onCreate*")),
            inherits_witness("android:fragment-view", "*Fragment", Some("onViewCreated")),
            inherits_witness("android:viewmodel-cleared", "*ViewModel", Some("onCleared")),
            inherits_witness("android:receiver", "BroadcastReceiver", Some("onReceive")),
            inherits_witness("android:service-bind", "*Service", Some("onBind")),
            marker_root("android:hilt-app", "*HiltAndroidApp"),
            marker_root("android:hilt-entry", "*AndroidEntryPoint"),
            marker_root("android:hilt-vm", "*HiltViewModel"),
            marker_root("android:compose-preview", "*Preview"),
        ],
    )
}

// --- Rust Packs ---

pub fn axum() -> RulePack {
    pack(
        "axum",
        "cargo",
        "Axum debug_handler macro and Tokio async entrypoint",
        &["tokio"],
        vec![marker_root("axum:debug-handler", "*debug_handler*")],
    )
}

pub fn actix() -> RulePack {
    pack(
        "actix",
        "cargo",
        "Actix-Web route attribute macros and async entrypoint",
        &[],
        vec![
            marker_root("actix:main", "*actix_web::main*"),
            marker_root("actix:get", "*get(*"),
            marker_root("actix:post", "*post(*"),
            marker_root("actix:put", "*put(*"),
            marker_root("actix:delete", "*delete(*"),
            marker_root("actix:patch", "*patch(*"),
            marker_root("actix:route", "*route(*"),
        ],
    )
}

pub fn tokio() -> RulePack {
    pack(
        "tokio",
        "cargo",
        "Tokio async main and test attribute macros",
        &[],
        vec![
            marker_root("tokio:main", "*tokio::main*"),
            marker_test("tokio:test", "*tokio::test*"),
        ],
    )
}

pub fn clap() -> RulePack {
    pack(
        "clap",
        "cargo",
        "Clap derive CLI structs, subcommands, and value enums",
        &[],
        vec![
            marker_witness("clap:parser", "*Parser*"),
            marker_witness("clap:subcommand", "*Subcommand*"),
            marker_witness("clap:args", "*Args*"),
            marker_witness("clap:value-enum", "*ValueEnum*"),
        ],
    )
}

pub fn serde() -> RulePack {
    pack(
        "serde",
        "cargo",
        "Serde Serialize/Deserialize derive macros",
        &[],
        vec![
            marker_witness("serde:serialize", "*Serialize*"),
            marker_witness("serde:deserialize", "*Deserialize*"),
        ],
    )
}

// --- Go Packs ---

pub fn gin() -> RulePack {
    pack("gin", "go", "Gin web framework conventions", &[], vec![])
}

pub fn cobra() -> RulePack {
    pack(
        "cobra",
        "go",
        "Cobra CLI command entrypoints",
        &[],
        vec![name_root("cobra:execute", "Execute")],
    )
}

pub fn grpc() -> RulePack {
    pack(
        "grpc",
        "go",
        "gRPC generated protobuf stubs and server implementations",
        &[],
        vec![
            file_tooling("grpc:pb-go", "*.pb.go"),
            inherits_witness("grpc:unimplemented", "Unimplemented*Server", None),
        ],
    )
}

// --- Swift Packs ---

pub fn swiftui() -> RulePack {
    pack(
        "swiftui",
        "swift",
        "SwiftUI View/App/ViewModifier bodies and #Preview providers",
        &[],
        vec![
            inherits_witness("swiftui:view-body", "View", Some("body")),
            inherits_witness("swiftui:app-body", "App", Some("body")),
            inherits_witness("swiftui:modifier-body", "ViewModifier", Some("body")),
            inherits_root("swiftui:preview-provider", "PreviewProvider"),
            marker_root("swiftui:preview", "Preview"),
        ],
    )
}

pub fn uikit() -> RulePack {
    pack(
        "uikit",
        "swift",
        "UIKit view controller and app/scene delegate lifecycle hooks",
        &[],
        vec![
            inherits_witness("uikit:vc-load", "UIViewController", Some("viewDidLoad")),
            inherits_witness(
                "uikit:vc-will-appear",
                "UIViewController",
                Some("viewWillAppear"),
            ),
            inherits_witness(
                "uikit:vc-did-appear",
                "UIViewController",
                Some("viewDidAppear"),
            ),
            inherits_witness(
                "uikit:vc-will-disappear",
                "UIViewController",
                Some("viewWillDisappear"),
            ),
            inherits_witness(
                "uikit:vc-did-disappear",
                "UIViewController",
                Some("viewDidDisappear"),
            ),
            inherits_witness(
                "uikit:app-delegate",
                "UIApplicationDelegate",
                Some("application"),
            ),
            inherits_witness(
                "uikit:scene-delegate",
                "UIWindowSceneDelegate",
                Some("scene*"),
            ),
        ],
    )
}
