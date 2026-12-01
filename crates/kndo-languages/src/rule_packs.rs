//! Built-in declarative framework `RulePack`s.
//!
//! These live strictly in `kndo-languages` (never in the language-agnostic core crates)
//! and can be opted into programmatically (`kndo::rule_packs::spring()`) or via `kndo.toml`
//! (`presets = ["react", "spring"]`).

use kndo_model::{Rule, RuleEffect, RulePack, RuleTrigger};
use smol_str::SmolStr;

/// All built-in preset names accepted by `by_name` and `kndo.toml`'s `presets = [...]`.
pub const AVAILABLE: &[&str] = &[
    "react",
    "nextjs",
    "spring",
    "ktor",
    "fastapi",
    "flask",
    "django",
    "axum",
    "actix",
    "swiftui",
];

/// Look up a built-in framework `RulePack` by case-insensitive preset name.
pub fn by_name(name: &str) -> Option<RulePack> {
    match name.trim().to_ascii_lowercase().as_str() {
        "react" => Some(react()),
        "nextjs" | "next" => Some(nextjs()),
        "spring" | "spring-boot" => Some(spring()),
        "ktor" => Some(ktor()),
        "fastapi" => Some(fastapi()),
        "flask" => Some(flask()),
        "django" => Some(django()),
        "axum" => Some(axum()),
        "actix" | "actix-web" => Some(actix()),
        "swiftui" => Some(swiftui()),
        _ => None,
    }
}

fn marker_root(id: &'static str, pattern: &'static str) -> Rule {
    Rule {
        id: SmolStr::new_static(id),
        trigger: RuleTrigger::Marker(SmolStr::new_static(pattern)),
        effect: RuleEffect::ProductionRoot,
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

/// React class lifecycle methods and error boundaries.
pub fn react() -> RulePack {
    RulePack {
        name: SmolStr::new_static("react"),
        rules: vec![
            inherits_witness("react:render", "Component", Some("render")),
            inherits_witness("react:mount", "Component", Some("componentDidMount")),
            inherits_witness("react:update", "Component", Some("componentDidUpdate")),
            inherits_witness("react:unmount", "Component", Some("componentWillUnmount")),
            inherits_witness("react:catch", "Component", Some("componentDidCatch")),
            inherits_witness("react:error-state", "Component", Some("getDerivedStateFromError")),
            inherits_witness("react:pure-render", "PureComponent", Some("render")),
        ],
    }
}

/// Next.js App Router / Pages Router conventions (route handlers, loaders, middleware).
pub fn nextjs() -> RulePack {
    let mut rules = react().rules;
    rules.extend([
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
    ]);
    RulePack {
        name: SmolStr::new_static("nextjs"),
        rules,
    }
}

/// Spring / Spring Boot dependency injection, web controllers, and scheduling annotations.
pub fn spring() -> RulePack {
    RulePack {
        name: SmolStr::new_static("spring"),
        rules: vec![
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
    }
}

/// Ktor application modules and Kotlinx Serialization entry types.
pub fn ktor() -> RulePack {
    RulePack {
        name: SmolStr::new_static("ktor"),
        rules: vec![
            name_root("ktor:module", "module"),
            marker_root("ktor:serializable", "*Serializable"),
        ],
    }
}

/// FastAPI route decorators and Pydantic validators.
pub fn fastapi() -> RulePack {
    RulePack {
        name: SmolStr::new_static("fastapi"),
        rules: vec![
            marker_root("fastapi:app-route", "app.*"),
            marker_root("fastapi:router-route", "router.*"),
            marker_root("fastapi:field-validator", "*validator*"),
            marker_root("fastapi:lifespan", "asynccontextmanager"),
        ],
    }
}

/// Flask route, blueprint, errorhandler, and CLI decorators.
pub fn flask() -> RulePack {
    RulePack {
        name: SmolStr::new_static("flask"),
        rules: vec![
            marker_root("flask:app-route", "app.*"),
            marker_root("flask:bp-route", "bp.*"),
            marker_root("flask:blueprint-route", "blueprint.*"),
            marker_root("flask:cli", "*cli.command"),
        ],
    }
}

/// Django views, models, serializers, admin classes, and URL routing tables.
pub fn django() -> RulePack {
    RulePack {
        name: SmolStr::new_static("django"),
        rules: vec![
            inherits_root("django:view", "*View"),
            inherits_root("django:model", "*Model"),
            inherits_root("django:serializer", "*Serializer"),
            inherits_root("django:admin", "*Admin"),
            inherits_root("django:app-config", "AppConfig"),
            name_root("django:urlpatterns", "urlpatterns"),
            marker_root("django:receiver", "*receiver"),
            marker_root("django:register", "*register"),
        ],
    }
}

/// Axum / Tokio async entrypoint macros and handlers.
pub fn axum() -> RulePack {
    RulePack {
        name: SmolStr::new_static("axum"),
        rules: vec![
            marker_root("axum:tokio-main", "*tokio::main*"),
            marker_root("axum:debug-handler", "*debug_handler*"),
        ],
    }
}

/// Actix-Web route attribute macros and entrypoint.
pub fn actix() -> RulePack {
    RulePack {
        name: SmolStr::new_static("actix"),
        rules: vec![
            marker_root("actix:main", "*actix_web::main*"),
            marker_root("actix:get", "*get(*"),
            marker_root("actix:post", "*post(*"),
            marker_root("actix:put", "*put(*"),
            marker_root("actix:delete", "*delete(*"),
            marker_root("actix:patch", "*patch(*"),
            marker_root("actix:route", "*route(*"),
        ],
    }
}

/// SwiftUI `View`/`App` bodies, previews, and property wrappers.
pub fn swiftui() -> RulePack {
    RulePack {
        name: SmolStr::new_static("swiftui"),
        rules: vec![
            inherits_witness("swiftui:view-body", "View", Some("body")),
            inherits_witness("swiftui:app-body", "App", Some("body")),
            inherits_witness("swiftui:modifier-body", "ViewModifier", Some("body")),
            inherits_root("swiftui:preview-provider", "PreviewProvider"),
            marker_root("swiftui:preview", "Preview"),
        ],
    }
}
