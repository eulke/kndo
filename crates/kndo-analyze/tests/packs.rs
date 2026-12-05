//! Unit & component tests for Milestone M2 in `kndo-analyze` using language-agnostic
//! `CodeGraph` fixtures (zero language/ecosystem literals).

use kndo_analyze::runner::run_checks;
use kndo_analyze::{
    CheckOptions, UnusedCode, compute_liveness, compute_unused_code, private_type_leak, test_only,
    undeclared_dependencies, unresolved_imports, unused_dependencies,
};
use kndo_graph::cache::CacheStats;
use kndo_graph::{CodeGraph, GraphFile, Nesting, ResolvedEdge};
use kndo_model::{
    ApiSurface, BoundaryRule, CallMatcher, Check, Confidence, DeclIdx, DepScope, DependencySpec,
    FileIR, FileId, FileRole, ImpliedDepRule, Import, ImportResolution, ImportShape, ImportTiming,
    LanguageSemantics, LivenessRule, ManifestRole, Marker, MetricMeasure, MetricRule, MetricTarget,
    OverrideRules, PackMeta, Param, PatternRule, ProjectPath, Receiver, RefIdx, RefKind, Reference,
    Relation, RelationKind, Resolution, ResolutionStats, RuleEffect, RulePack, RuleTrigger,
    RuntimeRules, Severity, Span, Suppression, Symbol, SymbolId, SymbolKind, SymbolMatcher,
    SymbolRequirement, TypeExpr, TypeExprKind, UnitId, UnitKind, UnitSpec, Visibility,
    VisibilityModel, WorkspaceDepPolicy,
};
use smol_str::SmolStr;
use std::collections::{BTreeMap, HashMap};

fn eco_a_semantics(strict_sig: bool, vis_model: VisibilityModel) -> LanguageSemantics {
    LanguageSemantics {
        ecosystem: Some("eco_a"),
        visibility_model: vis_model,
        strict_signature_visibility: strict_sig,
        ..LanguageSemantics::default()
    }
}

fn empty_graph() -> CodeGraph {
    CodeGraph {
        files: Vec::new(),
        path_to_file: BTreeMap::new(),
        project_files: Vec::new(),
        units: Vec::new(),
        manifest_incomplete: Vec::new(),
        launched_files: Vec::new(),
        outgoing_refs: HashMap::new(),
        incoming_refs: HashMap::new(),
        file_imports: Vec::new(),
        file_imported_by: Vec::new(),
        type_members: HashMap::new(),
        resolved_owner: HashMap::new(),
        supertypes: HashMap::new(),
        subtypes: HashMap::new(),
        external_supertypes: HashMap::new(),
        language_rules: Vec::new(),
        nesting: Nesting::default(),
        stats: ResolutionStats::default(),
        cache_stats: CacheStats::default(),
    }
}

fn make_sym(name: &str, kind: SymbolKind, vis: Visibility, span: Span) -> Symbol {
    Symbol {
        name: SmolStr::new(name),
        kind,
        visibility: vis,
        span,
        name_span: span,
        owner: None,
        owner_type: None,
        exported_as: None,
        additional_exports: Vec::new(),
        declared_type: None,
        return_type: None,
        params: Vec::new(),
        type_params: Vec::new(),
        is_static: false,
        markers: Vec::new(),
        init_ref: None,
        body_fingerprint: None,
        body_lines: 1,
        cyclomatic: 1,
    }
}

fn make_file(
    id: u32,
    path: &str,
    unit: Option<u32>,
    role: FileRole,
    sem: LanguageSemantics,
    symbols: Vec<Symbol>,
) -> GraphFile {
    let mut ir = FileIR::empty("lang_a");
    ir.role = role;
    ir.symbols = symbols;
    GraphFile {
        id: FileId(id),
        path: ProjectPath::new(path),
        unit: unit.map(UnitId),
        ir,
        import_resolutions: Vec::new(),
        ref_resolutions: Vec::new(),
        semantics: sem,
        line_starts: vec![0, 50, 100, 150, 200, 250, 300, 350, 400, 450],
    }
}

fn add_file(graph: &mut CodeGraph, gf: GraphFile) {
    let fid = gf.id;
    graph.path_to_file.insert(gf.path.clone(), fid);
    graph.project_files.push(gf.path.clone());
    graph.files.push(gf);
    graph.file_imports.push(Vec::new());
    graph.file_imported_by.push(Vec::new());
    graph.nesting = Nesting::new(&graph.files);
}

fn wire_hierarchy(graph: &mut CodeGraph) {
    for f in &graph.files {
        for (i, sym) in f.ir.symbols.iter().enumerate() {
            let sid = SymbolId::new(f.id, DeclIdx(i as u32));
            if let Some(o) = sym.owner {
                let oid = SymbolId::new(f.id, o);
                graph.type_members.entry(oid).or_default().push(sid);
            }
        }
        for rel in &f.ir.relations {
            let from_sid = SymbolId::new(f.id, rel.from);
            if matches!(
                rel.kind,
                RelationKind::Extends | RelationKind::Implements | RelationKind::Embeds
            ) {
                if let Some((ti, _)) =
                    f.ir.symbols
                        .iter()
                        .enumerate()
                        .find(|(_, s)| s.name == rel.target.name)
                {
                    let to_sid = SymbolId::new(f.id, DeclIdx(ti as u32));
                    graph.supertypes.entry(from_sid).or_default().push(to_sid);
                    graph.subtypes.entry(to_sid).or_default().push(from_sid);
                } else {
                    graph
                        .external_supertypes
                        .entry(from_sid)
                        .or_default()
                        .push(rel.target.name.clone());
                }
            }
        }
    }
}

fn add_edge(
    graph: &mut CodeGraph,
    from_file: FileId,
    from_sym: Option<SymbolId>,
    to_sym: SymbolId,
    kind: RefKind,
    name: &str,
    span: Span,
) {
    let f = &mut graph.files[from_file.index()];
    let r_idx = RefIdx(f.ir.references.len() as u32);
    f.ir.references.push(Reference {
        name: SmolStr::new(name),
        kind,
        receiver: Receiver::None,
        enclosing: from_sym.map(|s| s.index),
        local_target: None,
        via_import: None,
        arity: None,
        span,
    });
    f.ref_resolutions
        .push(Resolution::Project(smallvec::smallvec![to_sym]));
    let edge = ResolvedEdge {
        from_file,
        from_symbol: from_sym,
        ref_index: r_idx,
        to_symbol: to_sym,
        span,
    };
    if let Some(fs) = from_sym {
        graph
            .outgoing_refs
            .entry(fs)
            .or_default()
            .push(edge.clone());
    }
    graph.incoming_refs.entry(to_sym).or_default().push(edge);
}

#[test]
fn unused_dependencies_resolves_cross_unit_files_without_affecting_undeclared() {
    let mut g = empty_graph();
    g.units.push(UnitSpec {
        name: SmolStr::new("root"),
        ecosystem: SmolStr::new("eco_a"),
        kind: UnitKind::Library,
        root_dir: ProjectPath::new(""),
        source_roots: Vec::new(),
        excludes: Vec::new(),
        entries: Vec::new(),
        surface: ApiSurface::Private,
        subpackage_separator: Some('.'),
        module_path: None,
        dependencies: vec![DependencySpec {
            name: SmolStr::new("hoisted-dev"),
            import_names: Vec::new(),
            version: None,
            scope: DepScope::Dev,
            is_workspace_local: false,
        }],
        tool_invocations: Vec::new(),
        friends: Vec::new(),
        role: ManifestRole::Primary,
        dep_policy: WorkspaceDepPolicy::InheritRootDevDeps,
    });
    g.units.push(UnitSpec {
        name: SmolStr::new("CoreLib"),
        ecosystem: SmolStr::new("eco_a"),
        kind: UnitKind::Library,
        root_dir: ProjectPath::new("libs/core"),
        source_roots: Vec::new(),
        excludes: Vec::new(),
        entries: Vec::new(),
        surface: ApiSurface::AllExports,
        subpackage_separator: Some('.'),
        module_path: Some(SmolStr::new("core_mod")),
        dependencies: Vec::new(),
        tool_invocations: Vec::new(),
        friends: Vec::new(),
        role: ManifestRole::Primary,
        dep_policy: WorkspaceDepPolicy::InheritRootDevDeps,
    });
    g.units.push(UnitSpec {
        name: SmolStr::new("app"),
        ecosystem: SmolStr::new("eco_a"),
        kind: UnitKind::Executable,
        root_dir: ProjectPath::new("apps/web"),
        source_roots: Vec::new(),
        excludes: Vec::new(),
        entries: Vec::new(),
        surface: ApiSurface::Private,
        subpackage_separator: Some('.'),
        module_path: None,
        dependencies: vec![
            DependencySpec {
                name: SmolStr::new("corelib"),
                import_names: Vec::new(),
                version: None,
                scope: DepScope::Runtime,
                is_workspace_local: false,
            },
            DependencySpec {
                name: SmolStr::new("unused-dep"),
                import_names: Vec::new(),
                version: None,
                scope: DepScope::Runtime,
                is_workspace_local: false,
            },
        ],
        tool_invocations: Vec::new(),
        friends: Vec::new(),
        role: ManifestRole::Primary,
        dep_policy: WorkspaceDepPolicy::InheritRootDevDeps,
    });
    g.units.push(UnitSpec {
        name: SmolStr::new("hoisted-pkg"),
        ecosystem: SmolStr::new("eco_a"),
        kind: UnitKind::Library,
        root_dir: ProjectPath::new("libs/hoisted"),
        source_roots: Vec::new(),
        excludes: Vec::new(),
        entries: Vec::new(),
        surface: ApiSurface::AllExports,
        subpackage_separator: None,
        module_path: Some(SmolStr::new("hoisted-dev")),
        dependencies: Vec::new(),
        tool_invocations: Vec::new(),
        friends: Vec::new(),
        role: ManifestRole::Primary,
        dep_policy: WorkspaceDepPolicy::InheritRootDevDeps,
    });

    let sem = eco_a_semantics(true, VisibilityModel::ExplicitExport);
    let core_f = make_file(
        0,
        "libs/core/lib.src",
        Some(1),
        FileRole::Production,
        sem,
        vec![],
    );
    let hoisted_f = make_file(
        1,
        "libs/hoisted/lib.src",
        Some(3),
        FileRole::Production,
        sem,
        vec![],
    );
    let mut app_f = make_file(
        2,
        "apps/web/main.src",
        Some(2),
        FileRole::Production,
        sem,
        vec![],
    );
    app_f.ir.imports.push(Import {
        specifier: SmolStr::new("core_mod.sub"),
        shape: ImportShape::SideEffect,
        timing: ImportTiming::Load,
        span: Span::new(0, 10),
    });
    app_f
        .import_resolutions
        .push(ImportResolution::Files(smallvec::smallvec![FileId(0)]));
    app_f.ir.imports.push(Import {
        specifier: SmolStr::new("../libs/hoisted"),
        shape: ImportShape::SideEffect,
        timing: ImportTiming::Load,
        span: Span::new(11, 20),
    });
    app_f
        .import_resolutions
        .push(ImportResolution::Files(smallvec::smallvec![FileId(1)]));

    add_file(&mut g, core_f);
    add_file(&mut g, hoisted_f);
    add_file(&mut g, app_f);

    let liveness = compute_liveness(&g, &[]);
    let unused = compute_unused_code(&g, &liveness, &[]);
    let unused_deps = unused_dependencies(&g, &unused, &[]);
    let names: Vec<String> = unused_deps.iter().map(|f| f.subject.render()).collect();
    assert_eq!(names, vec!["app -> unused-dep"]);

    let undeclared = undeclared_dependencies(&g, &unused, &[]);
    assert!(
        undeclared.is_empty(),
        "cross-unit Files imports must never trigger undeclared_dependencies; got {undeclared:?}"
    );
}

#[test]
fn private_type_leak_gates_owners_aliases_and_generics_cleanly() {
    let mut g = empty_graph();
    g.units.push(UnitSpec {
        name: SmolStr::new("pub-lib"),
        ecosystem: SmolStr::new("eco_a"),
        kind: UnitKind::Library,
        root_dir: ProjectPath::new("pub"),
        source_roots: Vec::new(),
        excludes: Vec::new(),
        entries: vec![ProjectPath::new("pub/api.src")],
        surface: ApiSurface::EntriesOnly,
        subpackage_separator: None,
        module_path: None,
        dependencies: Vec::new(),
        tool_invocations: Vec::new(),
        friends: Vec::new(),
        role: ManifestRole::Primary,
        dep_policy: WorkspaceDepPolicy::StrictPerUnit,
    });
    g.units.push(UnitSpec {
        name: SmolStr::new("priv-lib"),
        ecosystem: SmolStr::new("eco_a"),
        kind: UnitKind::Library,
        root_dir: ProjectPath::new("priv"),
        source_roots: Vec::new(),
        excludes: Vec::new(),
        entries: Vec::new(),
        surface: ApiSurface::Private,
        subpackage_separator: None,
        module_path: None,
        dependencies: Vec::new(),
        tool_invocations: Vec::new(),
        friends: Vec::new(),
        role: ManifestRole::Primary,
        dep_policy: WorkspaceDepPolicy::StrictPerUnit,
    });

    // File 0: published library with strict_signature_visibility = true
    let priv_struct = make_sym(
        "Secret",
        SymbolKind::Type,
        Visibility::File,
        Span::new(0, 10),
    );
    let mut transparent_alias = make_sym(
        "LocalResult",
        SymbolKind::Type,
        Visibility::File,
        Span::new(11, 20),
    );
    transparent_alias.declared_type = Some(TypeExpr {
        name: SmolStr::new("Result"),
        qualifier: None,
        args: vec![TypeExpr::named("PubOut"), TypeExpr::builtin("Err")],
        kind: TypeExprKind::Builtin,
    });
    let mut leaking_alias = make_sym(
        "LeakAlias",
        SymbolKind::Type,
        Visibility::File,
        Span::new(21, 30),
    );
    leaking_alias.declared_type = Some(TypeExpr::named("Secret"));
    let pub_out = make_sym(
        "PubOut",
        SymbolKind::Type,
        Visibility::Exported,
        Span::new(31, 40),
    );

    let mut fn_ok = make_sym(
        "safe_fn",
        SymbolKind::Function,
        Visibility::Exported,
        Span::new(41, 50),
    );
    fn_ok.return_type = Some(TypeExpr::named("LocalResult"));

    let mut fn_leak_generic = make_sym(
        "leak_generic",
        SymbolKind::Function,
        Visibility::Exported,
        Span::new(51, 60),
    );
    fn_leak_generic.return_type = Some(TypeExpr {
        name: SmolStr::new("Option"),
        qualifier: None,
        args: vec![TypeExpr::named("LeakAlias")],
        kind: TypeExprKind::Builtin,
    });

    let pub_owner = make_sym(
        "PubClass",
        SymbolKind::Type,
        Visibility::Exported,
        Span::new(61, 120),
    );
    let mut pub_method = make_sym(
        "m",
        SymbolKind::Method,
        Visibility::Exported,
        Span::new(70, 90),
    );
    pub_method.owner = Some(DeclIdx(6));
    pub_method.params.push(Param {
        name: SmolStr::new("x"),
        ty: Some(TypeExpr::named("Secret")),
    });

    let priv_owner = make_sym(
        "PrivClass",
        SymbolKind::Type,
        Visibility::Unit,
        Span::new(121, 180),
    );
    let mut nested_owner = make_sym(
        "Inner",
        SymbolKind::Type,
        Visibility::Exported,
        Span::new(130, 170),
    );
    nested_owner.owner = Some(DeclIdx(8));
    let mut hidden_owner_method = make_sym(
        "hidden_m",
        SymbolKind::Method,
        Visibility::Exported,
        Span::new(140, 160),
    );
    hidden_owner_method.owner = Some(DeclIdx(9));
    hidden_owner_method.return_type = Some(TypeExpr::named("Secret"));

    let f0 = make_file(
        0,
        "pub/api.src",
        Some(0),
        FileRole::Production,
        eco_a_semantics(true, VisibilityModel::ExplicitExport),
        vec![
            priv_struct.clone(),
            transparent_alias,
            leaking_alias,
            pub_out,
            fn_ok,
            fn_leak_generic,
            pub_owner,
            pub_method,
            priv_owner,
            nested_owner,
            hidden_owner_method,
        ],
    );

    // File 1: strict_signature_visibility = false -> must skip!
    let mut f1_fn = make_sym(
        "non_strict_fn",
        SymbolKind::Function,
        Visibility::Exported,
        Span::new(11, 20),
    );
    f1_fn.return_type = Some(TypeExpr::named("Secret"));
    let f1 = make_file(
        1,
        "pub/non_strict.src",
        Some(0),
        FileRole::Production,
        eco_a_semantics(false, VisibilityModel::ExplicitExport),
        vec![priv_struct.clone(), f1_fn.clone()],
    );

    // File 2: ConventionOnly -> must skip!
    let f2 = make_file(
        2,
        "pub/conv.src",
        Some(0),
        FileRole::Production,
        eco_a_semantics(true, VisibilityModel::ConventionOnly),
        vec![priv_struct.clone(), f1_fn.clone()],
    );

    // File 3: ApiSurface::Private unit -> must skip!
    let f3 = make_file(
        3,
        "priv/lib.src",
        Some(1),
        FileRole::Production,
        eco_a_semantics(true, VisibilityModel::ExplicitExport),
        vec![priv_struct.clone(), f1_fn.clone()],
    );

    // File 4: FileRole::Test in published lib -> must skip!
    let f4 = make_file(
        4,
        "pub/test_api.src",
        Some(0),
        FileRole::Test,
        eco_a_semantics(true, VisibilityModel::ExplicitExport),
        vec![priv_struct, f1_fn],
    );

    add_file(&mut g, f0);
    add_file(&mut g, f1);
    add_file(&mut g, f2);
    add_file(&mut g, f3);
    add_file(&mut g, f4);
    wire_hierarchy(&mut g);

    let liveness = compute_liveness(&g, &[]);
    let leaks = private_type_leak(&g, &liveness, &UnusedCode::default(), &[]);
    let rendered: Vec<String> = leaks.iter().map(|f| f.subject.render()).collect();
    assert_eq!(
        rendered,
        vec!["pub/api.src#leak_generic", "pub/api.src#PubClass.m"]
    );
}

#[test]
fn file_role_seeding_checks_and_propagation_work_agnostically() {
    let mut g = empty_graph();
    g.units.push(UnitSpec {
        name: SmolStr::new("lib"),
        ecosystem: SmolStr::new("eco_a"),
        kind: UnitKind::Library,
        root_dir: ProjectPath::new("lib"),
        source_roots: Vec::new(),
        excludes: Vec::new(),
        entries: vec![ProjectPath::new("lib/index.src")],
        surface: ApiSurface::EntriesOnly,
        subpackage_separator: None,
        module_path: None,
        dependencies: Vec::new(),
        tool_invocations: Vec::new(),
        friends: Vec::new(),
        role: ManifestRole::Primary,
        dep_policy: WorkspaceDepPolicy::StrictPerUnit,
    });
    g.units.push(UnitSpec {
        name: SmolStr::new("cli"),
        ecosystem: SmolStr::new("eco_a"),
        kind: UnitKind::Executable,
        root_dir: ProjectPath::new("cli"),
        source_roots: Vec::new(),
        excludes: Vec::new(),
        entries: vec![ProjectPath::new("cli/main.src")],
        surface: ApiSurface::Private,
        subpackage_separator: None,
        module_path: None,
        dependencies: Vec::new(),
        tool_invocations: Vec::new(),
        friends: Vec::new(),
        role: ManifestRole::Primary,
        dep_policy: WorkspaceDepPolicy::StrictPerUnit,
    });

    let sem = eco_a_semantics(true, VisibilityModel::ExplicitExport);
    let mut sem_ext = sem;
    sem_ext.cross_import_extensions = true;
    sem_ext.co_compiles_namespace = true;

    // File 0: lib/index.src (barrel re-exporting Widget)
    let mut index_f = make_file(
        0,
        "lib/index.src",
        Some(0),
        FileRole::Production,
        sem,
        vec![],
    );
    index_f.ir.imports.push(Import {
        specifier: SmolStr::new("./widget"),
        shape: ImportShape::ReexportAll,
        timing: ImportTiming::Load,
        span: Span::new(0, 10),
    });
    index_f
        .import_resolutions
        .push(ImportResolution::Files(smallvec::smallvec![FileId(1)]));

    // File 1: lib/widget.src (exported class with Exported method + Owner-private dead method)
    let widget_cls = make_sym(
        "Widget",
        SymbolKind::Type,
        Visibility::Exported,
        Span::new(0, 60),
    );
    let mut widget_pub = make_sym(
        "render",
        SymbolKind::Method,
        Visibility::Exported,
        Span::new(10, 30),
    );
    widget_pub.owner = Some(DeclIdx(0));
    let mut widget_priv = make_sym(
        "dead_priv",
        SymbolKind::Method,
        Visibility::Owner,
        Span::new(31, 50),
    );
    widget_priv.owner = Some(DeclIdx(0));
    let widget_f = make_file(
        1,
        "lib/widget.src",
        Some(0),
        FileRole::Production,
        sem,
        vec![widget_cls, widget_pub, widget_priv],
    );

    // File 2: lib/fixture.src (Fixture with unresolved import -> skipped by incomplete_scopes + unresolved_imports + seeded TEST)
    let fix_sym = make_sym(
        "fix_helper",
        SymbolKind::Function,
        Visibility::Exported,
        Span::new(0, 20),
    );
    let mut fix_f = make_file(
        2,
        "lib/fixture.src",
        Some(0),
        FileRole::Fixture,
        sem,
        vec![fix_sym],
    );
    fix_f.ir.imports.push(Import {
        specifier: SmolStr::new("missing_fixture_pkg"),
        shape: ImportShape::SideEffect,
        timing: ImportTiming::Load,
        span: Span::new(0, 10),
    });
    fix_f.import_resolutions.push(ImportResolution::Unresolved);

    // File 3: lib/test.src (Test with unresolved import -> Severity::Warning)
    let mut test_f = make_file(3, "lib/test.src", Some(0), FileRole::Test, sem, vec![]);
    test_f.ir.imports.push(Import {
        specifier: SmolStr::new("missing_test_pkg"),
        shape: ImportShape::SideEffect,
        timing: ImportTiming::Load,
        span: Span::new(0, 10),
    });
    test_f.import_resolutions.push(ImportResolution::Unresolved);

    // File 4: lib/docs.src (Docs -> seeded TOOLING, skipped by test_only/internal_only)
    let docs_sym = make_sym(
        "doc_demo",
        SymbolKind::Function,
        Visibility::Exported,
        Span::new(0, 20),
    );
    let docs_f = make_file(
        4,
        "lib/docs.src",
        Some(0),
        FileRole::Docs,
        sem,
        vec![docs_sym],
    );

    // File 5: cli/main.src (Executable Production file with ProductionRoot struct + Witness field + dead field + dead struct)
    let mut cmd_sym = make_sym(
        "CliCmd",
        SymbolKind::Type,
        Visibility::Exported,
        Span::new(0, 80),
    );
    cmd_sym.markers.push(Marker {
        name: SmolStr::new("cli-cmd"),
        args: None,
        span: Span::new(0, 5),
    });
    let mut opt_field = make_sym(
        "opt",
        SymbolKind::Field,
        Visibility::Exported,
        Span::new(10, 30),
    );
    opt_field.owner = Some(DeclIdx(0));
    opt_field.markers.push(Marker {
        name: SmolStr::new("cli-opt"),
        args: None,
        span: Span::new(10, 15),
    });
    let mut dead_field = make_sym(
        "dead_f",
        SymbolKind::Field,
        Visibility::File,
        Span::new(31, 50),
    );
    dead_field.owner = Some(DeclIdx(0));
    let dead_struct = make_sym(
        "DeadExecType",
        SymbolKind::Type,
        Visibility::File,
        Span::new(90, 120),
    );
    // Interface + Subtype Field conformance
    let iface = make_sym(
        "HasKey",
        SymbolKind::Interface,
        Visibility::Exported,
        Span::new(130, 160),
    );
    let mut iface_prop = make_sym(
        "key",
        SymbolKind::Field,
        Visibility::Exported,
        Span::new(135, 155),
    );
    iface_prop.owner = Some(DeclIdx(4));
    let impl_t = make_sym(
        "ImplT",
        SymbolKind::Type,
        Visibility::Exported,
        Span::new(170, 210),
    );
    let mut impl_prop = make_sym(
        "key",
        SymbolKind::Field,
        Visibility::Exported,
        Span::new(175, 195),
    );
    impl_prop.owner = Some(DeclIdx(6));
    let mut main_fn = make_sym(
        "main",
        SymbolKind::Function,
        Visibility::Exported,
        Span::new(220, 260),
    );
    main_fn.markers.push(Marker {
        name: SmolStr::new("entry"),
        args: None,
        span: Span::new(220, 225),
    });
    let mut cli_f = make_file(
        5,
        "cli/main.src",
        Some(1),
        FileRole::Production,
        sem,
        vec![
            cmd_sym,
            opt_field,
            dead_field,
            dead_struct,
            iface,
            iface_prop,
            impl_t,
            impl_prop,
            main_fn,
        ],
    );
    cli_f.ir.relations.push(Relation {
        from: DeclIdx(6),
        kind: RelationKind::Implements,
        target: TypeExpr::named("HasKey"),
        span: Span::new(170, 175),
    });

    // File 6: lib/ext_only.src (co-compiled external extension file)
    let mut ext_method = make_sym(
        "ext_m",
        SymbolKind::Method,
        Visibility::Unit,
        Span::new(0, 20),
    );
    ext_method.owner_type = Some(TypeExpr::builtin("ExtStr"));
    let ext_f = make_file(
        6,
        "lib/ext_only.src",
        Some(0),
        FileRole::Production,
        sem_ext,
        vec![ext_method],
    );

    // File 7: lib/trait_mod.src (trait-impl-only Module vs normal unused Module)
    let trait_mod = make_sym(
        "foreign_impls",
        SymbolKind::Module,
        Visibility::File,
        Span::new(0, 50),
    );
    let impl_m = make_sym(
        "fmt",
        SymbolKind::Method,
        Visibility::Unit,
        Span::new(10, 40),
    );
    let dead_mod = make_sym(
        "dead_mod",
        SymbolKind::Module,
        Visibility::File,
        Span::new(60, 100),
    );
    let dead_mod_fn = make_sym(
        "nope",
        SymbolKind::Function,
        Visibility::File,
        Span::new(70, 90),
    );
    let mut mod_f = make_file(
        7,
        "lib/trait_mod.src",
        Some(0),
        FileRole::Production,
        sem,
        vec![trait_mod, impl_m, dead_mod, dead_mod_fn],
    );
    mod_f.ir.relations.push(Relation {
        from: DeclIdx(1),
        kind: RelationKind::Implements,
        target: TypeExpr::builtin("Fmt"),
        span: Span::new(10, 20),
    });

    add_file(&mut g, index_f);
    add_file(&mut g, widget_f);
    add_file(&mut g, fix_f);
    add_file(&mut g, test_f);
    add_file(&mut g, docs_f);
    add_file(&mut g, cli_f);
    add_file(&mut g, ext_f);
    add_file(&mut g, mod_f);
    wire_hierarchy(&mut g);

    // Connect main -> iface_prop (`HasKey.key`) so Field conformance propagates to `ImplT.key`
    add_edge(
        &mut g,
        FileId(5),
        Some(SymbolId::new(FileId(5), DeclIdx(8))),
        SymbolId::new(FileId(5), DeclIdx(5)),
        RefKind::Member,
        "key",
        Span::new(230, 240),
    );
    // Reference `mod_f` from `index_f` so `mod_f` is file-live
    add_edge(
        &mut g,
        FileId(0),
        None,
        SymbolId::new(FileId(7), DeclIdx(0)),
        RefKind::Bare,
        "x",
        Span::new(0, 5),
    );

    g.language_rules = vec![
        LivenessRule::new(
            "entry",
            RuleTrigger::Marker(SmolStr::new("entry")),
            RuleEffect::ProductionRoot,
        ),
        LivenessRule::new(
            "cli-cmd",
            RuleTrigger::Marker(SmolStr::new("cli-cmd")),
            RuleEffect::ProductionRoot,
        ),
        LivenessRule::new(
            "cli-opt",
            RuleTrigger::Marker(SmolStr::new("cli-opt")),
            RuleEffect::Witness,
        ),
    ];

    let liveness = compute_liveness(&g, &[]);
    assert!(
        liveness.is_file_alive(FileId(2)),
        "Fixture file must be seeded"
    );
    assert!(
        liveness.is_symbol_alive(SymbolId::new(FileId(2), DeclIdx(0))),
        "Fixture symbol must be seeded"
    );
    assert!(
        liveness.is_file_alive(FileId(4)),
        "Docs file must be seeded"
    );
    assert!(
        liveness.is_symbol_alive(SymbolId::new(FileId(4), DeclIdx(0))),
        "Docs symbol must be seeded"
    );
    assert!(
        liveness.is_file_alive(FileId(6)),
        "Co-compiled external-extension file must stay live"
    );
    assert!(
        liveness.is_symbol_alive(SymbolId::new(FileId(1), DeclIdx(1))),
        "Barrel-reexported Exported member must stay live"
    );
    assert!(
        !liveness.is_symbol_alive(SymbolId::new(FileId(1), DeclIdx(2))),
        "Private member of barrel class must stay unused"
    );
    assert!(
        liveness.is_symbol_alive(SymbolId::new(FileId(5), DeclIdx(1))),
        "ProductionRoot Witness field must stay live"
    );
    assert!(
        !liveness.is_symbol_alive(SymbolId::new(FileId(5), DeclIdx(2))),
        "Unmarked field on ProductionRoot must stay unused"
    );
    assert!(
        liveness.is_symbol_alive(SymbolId::new(FileId(5), DeclIdx(7))),
        "Subtype Field conforming to live Interface Field must stay live"
    );
    assert!(
        liveness.is_symbol_alive(SymbolId::new(FileId(7), DeclIdx(0))),
        "Trait-impl-only Module must stay live"
    );
    assert!(
        !liveness.is_symbol_alive(SymbolId::new(FileId(7), DeclIdx(2))),
        "Non-trait-impl dead Module must stay unused"
    );

    let unused_res = compute_unused_code(&g, &liveness, &[]).findings().to_vec();
    let unused_syms: Vec<String> = unused_res.iter().map(|f| f.subject.render()).collect();
    assert!(unused_syms.contains(&"cli/main.src#DeadExecType".to_string()));
    assert!(unused_syms.contains(&"cli/main.src#CliCmd.dead_f".to_string()));
    assert!(unused_syms.contains(&"lib/widget.src#Widget.dead_priv".to_string()));
    assert!(unused_syms.contains(&"lib/trait_mod.src#dead_mod".to_string()));
    assert!(
        unused_res
            .iter()
            .find(|f| f.subject.render() == "cli/main.src#DeadExecType")
            .is_some_and(|f| f.confidence == Confidence::Certain),
        "Fixture unresolved import must NOT degrade Production confidence"
    );

    let test_only_res = test_only(&g, &liveness, &compute_unused_code(&g, &liveness, &[]), &[]);
    assert!(
        test_only_res.is_empty(),
        "Non-prod roles must not emit test_only: {test_only_res:?}"
    );

    let unres = unresolved_imports(&g, &[]);
    assert_eq!(
        unres.len(),
        1,
        "Fixture unresolved import must be skipped; got {unres:?}"
    );
    assert_eq!(
        unres[0].severity,
        Severity::Warning,
        "Test unresolved import must downgrade to Warning"
    );
}

#[test]
fn rule_pack_knowledge_assertions_and_overrides_evaluate_agnostically() {
    let mut g = empty_graph();
    g.units.push(UnitSpec {
        name: SmolStr::new("web"),
        ecosystem: SmolStr::new("eco_a"),
        kind: UnitKind::Library,
        root_dir: ProjectPath::new("web"),
        source_roots: Vec::new(),
        excludes: Vec::new(),
        entries: vec![ProjectPath::new("web/index.src")],
        surface: ApiSurface::EntriesOnly,
        subpackage_separator: Some('/'),
        module_path: None,
        dependencies: vec![
            DependencySpec {
                name: SmolStr::new("orm"),
                import_names: Vec::new(),
                version: None,
                scope: DepScope::Runtime,
                is_workspace_local: false,
            },
            DependencySpec {
                name: SmolStr::new("implied-unused"),
                import_names: Vec::new(),
                version: None,
                scope: DepScope::Runtime,
                is_workspace_local: false,
            },
        ],
        tool_invocations: Vec::new(),
        friends: Vec::new(),
        role: ManifestRole::Primary,
        dep_policy: WorkspaceDepPolicy::StrictPerUnit,
    });
    g.units.push(UnitSpec {
        name: SmolStr::new("db"),
        ecosystem: SmolStr::new("eco_a"),
        kind: UnitKind::Library,
        root_dir: ProjectPath::new("db"),
        source_roots: Vec::new(),
        excludes: Vec::new(),
        entries: vec![ProjectPath::new("db/index.src")],
        surface: ApiSurface::EntriesOnly,
        subpackage_separator: None,
        module_path: None,
        dependencies: Vec::new(),
        tool_invocations: Vec::new(),
        friends: Vec::new(),
        role: ManifestRole::Primary,
        dep_policy: WorkspaceDepPolicy::StrictPerUnit,
    });

    let sem = eco_a_semantics(true, VisibilityModel::ExplicitExport);

    // File 0: web/ui/view.src (violates boundary, calls deprecated + forbidden, metric cyclomatic & param-count)
    let mut bad_fn = make_sym(
        "very_long_controller_function_name",
        SymbolKind::Function,
        Visibility::Unit,
        Span::new(0, 120),
    );
    bad_fn.cyclomatic = 12;
    bad_fn.params = vec![
        Param {
            name: SmolStr::new("a"),
            ty: None,
        },
        Param {
            name: SmolStr::new("b"),
            ty: None,
        },
        Param {
            name: SmolStr::new("c"),
            ty: None,
        },
    ];
    let mut ignored_fn = make_sym(
        "ignored_call",
        SymbolKind::Function,
        Visibility::Exported,
        Span::new(150, 200),
    );
    ignored_fn.cyclomatic = 1;
    let mut f_ui = make_file(
        0,
        "web/ui/view.src",
        Some(0),
        FileRole::Production,
        sem,
        vec![bad_fn, ignored_fn],
    );
    // Import to db/internal.src (violates forbid_imports_to + public_entries_only)
    f_ui.ir.imports.push(Import {
        specifier: SmolStr::new("../../db/internal"),
        shape: ImportShape::SideEffect,
        timing: ImportTiming::Load,
        span: Span::new(0, 20),
    });
    f_ui.import_resolutions
        .push(ImportResolution::Files(smallvec::smallvec![FileId(2)]));
    // Runtime stdlib pkg + implied undeclared pkg
    f_ui.ir.imports.push(Import {
        specifier: SmolStr::new("rt:core"),
        shape: ImportShape::SideEffect,
        timing: ImportTiming::Load,
        span: Span::new(21, 35),
    });
    f_ui.import_resolutions
        .push(ImportResolution::ExternalPackage(SmolStr::new("rt:core")));
    f_ui.ir.imports.push(Import {
        specifier: SmolStr::new("orm"),
        shape: ImportShape::SideEffect,
        timing: ImportTiming::Load,
        span: Span::new(35, 36),
    });
    f_ui.import_resolutions
        .push(ImportResolution::ExternalPackage(SmolStr::new("orm")));
    f_ui.ir.imports.push(Import {
        specifier: SmolStr::new("orm/driver"),
        shape: ImportShape::SideEffect,
        timing: ImportTiming::Load,
        span: Span::new(36, 49),
    });
    f_ui.import_resolutions
        .push(ImportResolution::ExternalPackage(SmolStr::new(
            "orm-driver",
        )));
    f_ui.ir.suppressions.push(Suppression {
        category: SmolStr::new("no-deprecated-calls"),
        line: 5, // line_starts[4] = 200, span 160..170 is on line 4, so s.line == 5? Wait: line_of(160) = 4, s.line = 4!
        span: Span::new(155, 175),
    });

    // File 1: web/index.src
    let mut f_web_idx = make_file(
        1,
        "web/index.src",
        Some(0),
        FileRole::Production,
        sem,
        vec![],
    );
    f_web_idx.ir.imports.push(Import {
        specifier: SmolStr::new("./ui/view"),
        shape: ImportShape::ReexportAll,
        timing: ImportTiming::Load,
        span: Span::new(0, 10),
    });
    f_web_idx
        .import_resolutions
        .push(ImportResolution::Files(smallvec::smallvec![FileId(0)]));

    // File 2: db/internal.src (has @deprecated function)
    let mut dep_fn = make_sym(
        "old_query",
        SymbolKind::Function,
        Visibility::Exported,
        Span::new(0, 40),
    );
    dep_fn.markers.push(Marker {
        name: SmolStr::new("deprecated"),
        args: None,
        span: Span::new(0, 10),
    });
    let f_db_int = make_file(
        2,
        "db/internal.src",
        Some(1),
        FileRole::Production,
        sem,
        vec![dep_fn],
    );

    // File 3: db/index.src
    let f_db_idx = make_file(
        3,
        "db/index.src",
        Some(1),
        FileRole::Production,
        sem,
        vec![],
    );

    add_file(&mut g, f_ui);
    add_file(&mut g, f_web_idx);
    add_file(&mut g, f_db_int);
    add_file(&mut g, f_db_idx);
    g.file_imports[0].push((FileId(2), ImportTiming::Load));
    g.file_imported_by[2].push(FileId(0));
    g.file_imports[1].push((FileId(0), ImportTiming::Load));
    g.file_imported_by[0].push(FileId(1));
    // Non-source forbidden extension file
    g.project_files.push(ProjectPath::new("web/ui/legacy.bad"));
    g.project_files.push(ProjectPath::new("web/orm.cfg"));

    // Cross-file call from `bad_fn` (line 2) -> `old_query` (@deprecated)
    add_edge(
        &mut g,
        FileId(0),
        Some(SymbolId::new(FileId(0), DeclIdx(0))),
        SymbolId::new(FileId(2), DeclIdx(0)),
        RefKind::Call,
        "old_query",
        Span::new(60, 75),
    );
    // Cross-file call from `ignored_fn` (line 4) -> `old_query` (@deprecated), suppressed via line 4 kndo-ignore
    add_edge(
        &mut g,
        FileId(0),
        Some(SymbolId::new(FileId(0), DeclIdx(1))),
        SymbolId::new(FileId(2), DeclIdx(0)),
        RefKind::Call,
        "old_query",
        Span::new(160, 175),
    );
    // Fix suppression line to match line_of(160) == 4
    g.files[0].ir.suppressions[0].line = 4;

    let pack = RulePack {
        pack: PackMeta {
            id: SmolStr::new("arch-pack"),
            ecosystem: Some(SmolStr::new("eco_a")),
            ..PackMeta::default()
        },
        runtime: RuntimeRules {
            stdlib_prefixes: vec![SmolStr::new("rt:")],
            ..RuntimeRules::default()
        },
        implied_deps: vec![ImpliedDepRule {
            id: Some(SmolStr::new("orm-implied")),
            when_dep: Some(SmolStr::new("orm")),
            when_file: Some(SmolStr::new("orm.cfg")),
            implies: vec![SmolStr::new("implied-unused"), SmolStr::new("orm-driver")],
            satisfies_unused: true,
            satisfies_undeclared: true,
        }],
        liveness: vec![LivenessRule {
            id: SmolStr::new("live-view"),
            trigger: RuleTrigger::Name {
                pattern: SmolStr::new("very_long_*"),
                roles: vec![FileRole::Production],
            },
            effect: RuleEffect::ProductionRoot,
            roles: Vec::new(),
        }],
        boundaries: vec![BoundaryRule {
            id: SmolStr::new("no-ui-to-db"),
            description: None,
            severity: Severity::Error,
            from: vec![SmolStr::new("web/ui/**")],
            forbid_imports_to: vec![SmolStr::new("db/**")],
            allow_only_imports_to: Vec::new(),
            forbid_packages: Vec::new(),
            public_entries_only: true,
            roles: Vec::new(),
        }],
        metrics: vec![
            MetricRule {
                id: SmolStr::new("max-cc"),
                description: None,
                severity: Severity::Warning,
                target: MetricTarget::Symbol,
                measure: MetricMeasure::Cyclomatic,
                max: 5,
                scope: Vec::new(),
                roles: Vec::new(),
            },
            MetricRule {
                id: SmolStr::new("max-params"),
                description: None,
                severity: Severity::Warning,
                target: MetricTarget::Symbol,
                measure: MetricMeasure::ParamCount,
                max: 2,
                scope: Vec::new(),
                roles: Vec::new(),
            },
            MetricRule {
                id: SmolStr::new("max-repo-files"),
                description: None,
                severity: Severity::Info,
                target: MetricTarget::Repo,
                measure: MetricMeasure::FileCount,
                max: 2,
                scope: Vec::new(),
                roles: Vec::new(),
            },
        ],
        patterns: vec![
            PatternRule {
                id: SmolStr::new("no-deprecated-calls"),
                description: None,
                severity: Severity::Warning,
                scope: Vec::new(),
                roles: Vec::new(),
                forbid_calls: vec![CallMatcher::Marked {
                    marker: SmolStr::new("deprecated"),
                }],
                match_symbol: None,
                require: None,
                forbid_extensions: Vec::new(),
                max_name_len: None,
            },
            PatternRule {
                id: SmolStr::new("forbid-bad-ext"),
                description: None,
                severity: Severity::Warning,
                scope: Vec::new(),
                roles: Vec::new(),
                forbid_calls: Vec::new(),
                match_symbol: None,
                require: None,
                forbid_extensions: vec![SmolStr::new(".bad")],
                max_name_len: None,
            },
            PatternRule {
                id: SmolStr::new("controller-contract"),
                description: None,
                severity: Severity::Warning,
                scope: Vec::new(),
                roles: Vec::new(),
                forbid_calls: Vec::new(),
                match_symbol: Some(SymbolMatcher {
                    name: Some(SmolStr::new("*controller*")),
                    ..SymbolMatcher::default()
                }),
                require: Some(SymbolRequirement {
                    visibility: Some(Visibility::Exported),
                    ..SymbolRequirement::default()
                }),
                forbid_extensions: Vec::new(),
                max_name_len: Some(20),
            },
        ],
        overrides: OverrideRules {
            disable_checks: vec![Check::Unused],
            severity: BTreeMap::from([(SmolStr::new("max-cc"), Severity::Error)]),
            ..OverrideRules::default()
        },
        ..RulePack::default()
    };

    let report = run_checks(&g, &CheckOptions::default().with_pack(pack));
    assert_eq!(
        report.suppressed, 1,
        "line-4 kndo-ignore: no-deprecated-calls must suppress 1 finding"
    );

    // Disabled Unused check + satisfied runtime/implied deps emit 0 dep/unused findings
    assert!(
        !report.findings.iter().any(|f| matches!(
            f.check,
            Check::Unused | Check::UnusedDependency | Check::UndeclaredDependency
        )),
        "unexpected unused/dep findings: {:?}",
        report.findings
    );

    let rule_ids: Vec<(&str, Severity)> = report
        .findings
        .iter()
        .filter_map(|f| f.rule_id.as_deref().map(|r| (r, f.severity)))
        .collect();
    assert!(rule_ids.contains(&("no-ui-to-db", Severity::Error)));
    assert!(
        rule_ids.contains(&("max-cc", Severity::Error)),
        "severity override must promote max-cc to Error: {rule_ids:?}"
    );
    assert!(rule_ids.contains(&("max-params", Severity::Warning)));
    assert!(rule_ids.contains(&("max-repo-files", Severity::Info)));
    assert!(rule_ids.contains(&("no-deprecated-calls", Severity::Warning)));
    assert!(rule_ids.contains(&("forbid-bad-ext", Severity::Warning)));
    assert!(rule_ids.contains(&("controller-contract", Severity::Warning)));
}

#[test]
fn all_metric_targets_and_runtime_ambiguous_suppression_work() {
    let mut g = empty_graph();
    g.units.push(UnitSpec {
        name: SmolStr::new("u1"),
        ecosystem: SmolStr::new("eco_a"),
        kind: UnitKind::Library,
        root_dir: ProjectPath::new("a"),
        source_roots: Vec::new(),
        excludes: Vec::new(),
        entries: vec![ProjectPath::new("a/entry.src")],
        surface: ApiSurface::EntriesOnly,
        subpackage_separator: None,
        module_path: None,
        dependencies: vec![DependencySpec {
            name: SmolStr::new("d1"),
            import_names: Vec::new(),
            version: None,
            scope: DepScope::Runtime,
            is_workspace_local: false,
        }],
        tool_invocations: Vec::new(),
        friends: Vec::new(),
        role: ManifestRole::Primary,
        dep_policy: WorkspaceDepPolicy::StrictPerUnit,
    });
    g.units.push(UnitSpec {
        name: SmolStr::new("u2"),
        ecosystem: SmolStr::new("eco_a"),
        kind: UnitKind::Library,
        root_dir: ProjectPath::new("b"),
        source_roots: Vec::new(),
        excludes: Vec::new(),
        entries: vec![ProjectPath::new("b/mid.src")],
        surface: ApiSurface::EntriesOnly,
        subpackage_separator: None,
        module_path: None,
        dependencies: Vec::new(),
        tool_invocations: Vec::new(),
        friends: Vec::new(),
        role: ManifestRole::Primary,
        dep_policy: WorkspaceDepPolicy::StrictPerUnit,
    });

    let sem = eco_a_semantics(true, VisibilityModel::ExplicitExport);
    let mut s_entry = make_sym(
        "entry_fn",
        SymbolKind::Function,
        Visibility::Exported,
        Span::new(0, 30),
    );
    s_entry.cyclomatic = 3;
    let mut f0 = make_file(
        0,
        "a/entry.src",
        Some(0),
        FileRole::Production,
        sem,
        vec![s_entry],
    );
    f0.ir.imports.push(Import {
        specifier: SmolStr::new("rt:std"),
        shape: ImportShape::SideEffect,
        timing: ImportTiming::Load,
        span: Span::new(0, 5),
    });
    f0.import_resolutions.push(ImportResolution::Unresolved);
    f0.ir.references.push(Reference {
        name: SmolStr::new("CustomBuiltin"),
        kind: RefKind::Bare,
        receiver: Receiver::None,
        enclosing: Some(DeclIdx(0)),
        local_target: None,
        via_import: None,
        arity: None,
        span: Span::new(10, 20),
    });
    f0.ref_resolutions.push(Resolution::Ambiguous {
        reason: kndo_model::AmbiguityReason::UnresolvedName,
        candidates: smallvec::SmallVec::new(),
    });

    let mut s_mid = make_sym(
        "mid_fn",
        SymbolKind::Function,
        Visibility::Exported,
        Span::new(0, 30),
    );
    s_mid.cyclomatic = 4;
    let f1 = make_file(
        1,
        "b/mid.src",
        Some(1),
        FileRole::Production,
        sem,
        vec![s_mid],
    );

    let s_leaf = make_sym(
        "CustomBuiltin",
        SymbolKind::Function,
        Visibility::File,
        Span::new(0, 20),
    );
    let f2 = make_file(
        2,
        "b/leaf.src",
        Some(1),
        FileRole::Production,
        sem,
        vec![s_leaf],
    );

    add_file(&mut g, f0);
    add_file(&mut g, f1);
    add_file(&mut g, f2);
    g.file_imports[0].push((FileId(1), ImportTiming::Load));
    g.file_imported_by[1].push(FileId(0));
    g.file_imports[1].push((FileId(2), ImportTiming::Load));
    g.file_imported_by[2].push(FileId(1));
    add_edge(
        &mut g,
        FileId(0),
        Some(SymbolId::new(FileId(0), DeclIdx(0))),
        SymbolId::new(FileId(1), DeclIdx(0)),
        RefKind::Call,
        "mid_fn",
        Span::new(5, 10),
    );
    add_edge(
        &mut g,
        FileId(1),
        Some(SymbolId::new(FileId(1), DeclIdx(0))),
        SymbolId::new(FileId(2), DeclIdx(0)),
        RefKind::Call,
        "CustomBuiltin",
        Span::new(5, 10),
    );

    let pack = RulePack {
        pack: PackMeta {
            id: SmolStr::new("metrics-pack"),
            ecosystem: Some(SmolStr::new("eco_a")),
            ..PackMeta::default()
        },
        runtime: RuntimeRules {
            stdlib_prefixes: vec![SmolStr::new("rt:")],
            builtin_types: vec![SmolStr::new("CustomBuiltin")],
            ..RuntimeRules::default()
        },
        metrics: vec![
            MetricRule {
                id: SmolStr::new("f-blast"),
                description: None,
                severity: Severity::Warning,
                target: MetricTarget::File,
                measure: MetricMeasure::BlastRadius,
                max: 1,
                scope: Vec::new(),
                roles: Vec::new(),
            },
            MetricRule {
                id: SmolStr::new("d-fan-in"),
                description: None,
                severity: Severity::Warning,
                target: MetricTarget::Dir,
                measure: MetricMeasure::FanIn,
                max: 0,
                scope: Vec::new(),
                roles: Vec::new(),
            },
            MetricRule {
                id: SmolStr::new("s-blast"),
                description: None,
                severity: Severity::Warning,
                target: MetricTarget::Symbol,
                measure: MetricMeasure::BlastRadius,
                max: 1,
                scope: Vec::new(),
                roles: Vec::new(),
            },
            MetricRule {
                id: SmolStr::new("u-deps"),
                description: None,
                severity: Severity::Warning,
                target: MetricTarget::Unit,
                measure: MetricMeasure::UnitDeps,
                max: 0,
                scope: Vec::new(),
                roles: Vec::new(),
            },
            MetricRule {
                id: SmolStr::new("r-cc"),
                description: None,
                severity: Severity::Warning,
                target: MetricTarget::Repo,
                measure: MetricMeasure::Cyclomatic,
                max: 6,
                scope: Vec::new(),
                roles: Vec::new(),
            },
        ],
        ..RulePack::default()
    };

    let rep = run_checks(&g, &CheckOptions::default().with_pack(pack));
    assert!(
        !rep.findings
            .iter()
            .any(|f| f.check == Check::UnresolvedImport)
    );
    assert!(
        rep.findings
            .iter()
            .any(|f| f.rule_id.as_deref() == Some("f-blast") && f.subject.render() == "b/leaf.src"),
        "b/leaf.src blast-radius is 2 (>1): {:?}",
        rep.findings
    );
    assert!(
        rep.findings
            .iter()
            .any(|f| f.rule_id.as_deref() == Some("d-fan-in") && f.subject.render() == "b"),
        "dir `b` fan-in is 1 (>0): {:?}",
        rep.findings
    );
    assert!(
        rep.findings
            .iter()
            .any(|f| f.rule_id.as_deref() == Some("s-blast")
                && f.subject.render() == "b/leaf.src#CustomBuiltin"),
        "CustomBuiltin blast-radius is 2 (>1): {:?}",
        rep.findings
    );
    assert!(
        rep.findings
            .iter()
            .any(|f| f.rule_id.as_deref() == Some("u-deps") && f.subject.render() == "u1"),
        "unit `u1` deps is 1 (>0): {:?}",
        rep.findings
    );
    assert!(
        rep.findings.iter().any(|f| f.rule_id.as_deref() == Some("r-cc") && f.subject == kndo_model::Subject::Repo),
        "repo cyclomatic is 8 (>6): {:?}",
        rep.findings
    );

    let liv = compute_liveness(
        &g,
        &[RulePack {
            pack: PackMeta {
                id: SmolStr::new("rt-only"),
                ecosystem: Some(SmolStr::new("eco_a")),
                ..PackMeta::default()
            },
            runtime: RuntimeRules {
                builtin_types: vec![SmolStr::new("CustomBuiltin")],
                ..RuntimeRules::default()
            },
            ..RulePack::default()
        }],
    );
    assert!(!liv.is_ambiguous_name("CustomBuiltin"));
}

#[test]
fn m2_iter2_regression_cyclic_aliases_exempt_paths_nested_inherits_stdlib_and_finding_id() {
    use kndo_analyze::packs::RuntimeOverlay;
    use kndo_model::FindingId;

    // 1. Cyclic private type aliases in `private_type_leak` + safe non-cyclic alias
    let mut g_alias = empty_graph();
    g_alias.units.push(UnitSpec {
        name: SmolStr::new("pub-lib"),
        ecosystem: SmolStr::new("eco_a"),
        kind: UnitKind::Library,
        root_dir: ProjectPath::new("lib"),
        source_roots: Vec::new(),
        excludes: Vec::new(),
        entries: vec![ProjectPath::new("lib/api.src")],
        surface: ApiSurface::AllExports,
        subpackage_separator: None,
        module_path: None,
        dependencies: Vec::new(),
        tool_invocations: Vec::new(),
        friends: Vec::new(),
        role: ManifestRole::Primary,
        dep_policy: WorkspaceDepPolicy::StrictPerUnit,
    });
    let mut alias_a = make_sym(
        "AliasA",
        SymbolKind::Type,
        Visibility::File,
        Span::new(0, 10),
    );
    alias_a.declared_type = Some(TypeExpr::named("AliasB"));
    let mut alias_b = make_sym(
        "AliasB",
        SymbolKind::Type,
        Visibility::File,
        Span::new(11, 20),
    );
    alias_b.declared_type = Some(TypeExpr::named("AliasA"));
    let pub_ok = make_sym(
        "PubOk",
        SymbolKind::Type,
        Visibility::Exported,
        Span::new(21, 30),
    );
    let mut safe_alias = make_sym(
        "SafeAlias",
        SymbolKind::Type,
        Visibility::File,
        Span::new(31, 40),
    );
    safe_alias.declared_type = Some(TypeExpr::named("PubOk"));
    let mut leak_cyclic = make_sym(
        "leak_cyclic",
        SymbolKind::Function,
        Visibility::Exported,
        Span::new(41, 50),
    );
    leak_cyclic.return_type = Some(TypeExpr::named("AliasA"));
    let mut safe_fn = make_sym(
        "safe_fn",
        SymbolKind::Function,
        Visibility::Exported,
        Span::new(51, 60),
    );
    safe_fn.return_type = Some(TypeExpr::named("SafeAlias"));
    let f_alias = make_file(
        0,
        "lib/api.src",
        Some(0),
        FileRole::Production,
        eco_a_semantics(true, VisibilityModel::ExplicitExport),
        vec![alias_a, alias_b, pub_ok, safe_alias, leak_cyclic, safe_fn],
    );
    add_file(&mut g_alias, f_alias);
    let liv_alias = compute_liveness(&g_alias, &[]);
    let leaks = private_type_leak(&g_alias, &liv_alias, &UnusedCode::default(), &[]);
    let leak_subjects: Vec<String> = leaks.iter().map(|f| f.subject.render()).collect();
    assert_eq!(leak_subjects, vec!["lib/api.src#leak_cyclic"]);

    // 2. `[overrides].exempt_paths` on `Subject::Dir` and `Subject::Dependency`
    let mut g_ov = empty_graph();
    g_ov.units.push(UnitSpec {
        name: SmolStr::new("root-pkg"),
        ecosystem: SmolStr::new("eco_a"),
        kind: UnitKind::Library,
        root_dir: ProjectPath::new(""),
        source_roots: Vec::new(),
        excludes: Vec::new(),
        entries: vec![ProjectPath::new("main.src")],
        surface: ApiSurface::Private,
        subpackage_separator: None,
        module_path: None,
        dependencies: vec![DependencySpec {
            name: SmolStr::new("root-unused"),
            import_names: Vec::new(),
            version: None,
            scope: DepScope::Runtime,
            is_workspace_local: false,
        }],
        tool_invocations: Vec::new(),
        friends: Vec::new(),
        role: ManifestRole::Primary,
        dep_policy: WorkspaceDepPolicy::StrictPerUnit,
    });
    g_ov.units.push(UnitSpec {
        name: SmolStr::new("legacy-pkg"),
        ecosystem: SmolStr::new("eco_a"),
        kind: UnitKind::Library,
        root_dir: ProjectPath::new("legacy"),
        source_roots: Vec::new(),
        excludes: Vec::new(),
        entries: vec![ProjectPath::new("legacy/index.src")],
        surface: ApiSurface::Private,
        subpackage_separator: None,
        module_path: None,
        dependencies: vec![DependencySpec {
            name: SmolStr::new("unused-dep"),
            import_names: Vec::new(),
            version: None,
            scope: DepScope::Runtime,
            is_workspace_local: false,
        }],
        tool_invocations: Vec::new(),
        friends: Vec::new(),
        role: ManifestRole::Primary,
        dep_policy: WorkspaceDepPolicy::StrictPerUnit,
    });
    let sem = eco_a_semantics(true, VisibilityModel::ExplicitExport);
    let f_ui_a = make_file(
        0,
        "src/ui/a.src",
        Some(0),
        FileRole::Production,
        sem,
        vec![],
    );
    let f_ui_b = make_file(
        1,
        "src/ui/b.src",
        Some(0),
        FileRole::Production,
        sem,
        vec![],
    );
    let f_keep = make_file(
        2,
        "src/keep/a.src",
        Some(0),
        FileRole::Production,
        sem,
        vec![],
    );
    let f_keep_b = make_file(
        3,
        "src/keep/b.src",
        Some(0),
        FileRole::Production,
        sem,
        vec![],
    );
    let f_leg = make_file(
        4,
        "legacy/index.src",
        Some(1),
        FileRole::Production,
        sem,
        vec![],
    );
    add_file(&mut g_ov, f_ui_a);
    add_file(&mut g_ov, f_ui_b);
    add_file(&mut g_ov, f_keep);
    add_file(&mut g_ov, f_keep_b);
    add_file(&mut g_ov, f_leg);

    let mut ov_pack = RulePack {
        pack: PackMeta {
            id: SmolStr::new("ov-pack"),
            ecosystem: Some(SmolStr::new("eco_a")),
            ..PackMeta::default()
        },
        metrics: vec![MetricRule {
            id: SmolStr::new("dir-max-1"),
            description: None,
            severity: Severity::Warning,
            target: MetricTarget::Dir,
            measure: MetricMeasure::FileCount,
            max: 1,
            scope: Vec::new(),
            roles: Vec::new(),
        }],
        overrides: OverrideRules {
            disable_checks: vec![Check::Unused, Check::InternalOnly],
            exempt_paths: vec![
                SmolStr::new("src/ui/**"),
                SmolStr::new("legacy/**"),
                SmolStr::new("src/keep/*.ts"),
            ],
            ..OverrideRules::default()
        },
        ..RulePack::default()
    };
    let rep_ov = run_checks(&g_ov, &CheckOptions::default().with_pack(ov_pack.clone()));
    assert!(
        !rep_ov.findings.iter().any(
            |f| matches!(&f.subject, kndo_model::Subject::Dir { path } if path.as_str() == "src/ui")
        ),
        "`src/ui/**` must exempt Subject::Dir(\"src/ui\"): {:?}",
        rep_ov.findings
    );
    assert!(
        rep_ov
            .findings
            .iter()
            .any(|f| matches!(&f.subject, kndo_model::Subject::Dir { path } if path.as_str() == "src/keep")),
        "`src/keep/*.ts` must NOT exempt Subject::Dir(\"src/keep\"): {:?}",
        rep_ov.findings
    );
    assert!(
        !rep_ov.findings.iter().any(
            |f| matches!(&f.subject, kndo_model::Subject::Dependency { unit, .. } if unit == "legacy-pkg")
        ),
        "`legacy/**` must exempt Subject::Dependency on legacy-pkg: {:?}",
        rep_ov.findings
    );
    assert!(
        rep_ov.findings.iter().any(
            |f| matches!(&f.subject, kndo_model::Subject::Dependency { unit, .. } if unit == "root-pkg")
        ),
        "`legacy/**` must NOT exempt root-pkg with empty root_dir: {:?}",
        rep_ov.findings
    );

    // Exact path without `/**` also exempts `Dir`
    ov_pack.overrides.exempt_paths = vec![SmolStr::new("src/keep")];
    let rep_ov_exact = run_checks(&g_ov, &CheckOptions::default().with_pack(ov_pack));
    assert!(
        !rep_ov_exact
            .findings
            .iter()
            .any(|f| matches!(&f.subject, kndo_model::Subject::Dir { path } if path.as_str() == "src/keep")),
        "exact `src/keep` must exempt Subject::Dir(\"src/keep\")"
    );

    // 3. Nested `symbol_inherits_from` inside `SymbolKind::Module`
    let mut g_nest = empty_graph();
    let outer_mod = make_sym(
        "OuterMod",
        SymbolKind::Module,
        Visibility::Exported,
        Span::new(0, 100),
    );
    let mut nested_ctrl = make_sym(
        "NestedCtrl",
        SymbolKind::Type,
        Visibility::Unit,
        Span::new(10, 80),
    );
    nested_ctrl.owner = Some(DeclIdx(0));
    let base_ctrl = make_sym(
        "BaseCtrl",
        SymbolKind::Type,
        Visibility::Exported,
        Span::new(110, 140),
    );
    let mut f_nest = make_file(
        0,
        "src/mod.src",
        None,
        FileRole::Production,
        sem,
        vec![outer_mod, nested_ctrl, base_ctrl],
    );
    f_nest.ir.relations.push(Relation {
        from: DeclIdx(1),
        kind: RelationKind::Extends,
        target: TypeExpr::named("BaseCtrl"),
        span: Span::new(20, 30),
    });
    add_file(&mut g_nest, f_nest);
    wire_hierarchy(&mut g_nest);
    let nest_pack = RulePack {
        pack: PackMeta {
            id: SmolStr::new("nest-pack"),
            ecosystem: Some(SmolStr::new("eco_a")),
            ..PackMeta::default()
        },
        patterns: vec![PatternRule {
            id: SmolStr::new("ctrl-must-export"),
            description: None,
            severity: Severity::Warning,
            scope: Vec::new(),
            roles: Vec::new(),
            forbid_calls: Vec::new(),
            match_symbol: Some(SymbolMatcher {
                kind: Some(SymbolKind::Type),
                inherits_from: Some(SmolStr::new("BaseCtrl")),
                ..SymbolMatcher::default()
            }),
            require: Some(SymbolRequirement {
                visibility: Some(Visibility::Exported),
                ..SymbolRequirement::default()
            }),
            forbid_extensions: Vec::new(),
            max_name_len: None,
        }],
        overrides: OverrideRules {
            disable_checks: vec![Check::Unused],
            ..OverrideRules::default()
        },
        ..RulePack::default()
    };
    let rep_nest = run_checks(&g_nest, &CheckOptions::default().with_pack(nest_pack));
    assert!(
        rep_nest.findings.iter().any(|f| {
            f.rule_id.as_deref() == Some("ctrl-must-export")
                && f.subject.render() == "src/mod.src#OuterMod.NestedCtrl"
        }),
        "nested type inheriting BaseCtrl inside Module must match: {:?}",
        rep_nest.findings
    );

    // 4. `RuntimeRules.stdlib_prefixes` boundary safety
    let rt_overlay = RuntimeOverlay::from_packs(&[RulePack {
        pack: PackMeta {
            id: SmolStr::new("rt-prefix"),
            ecosystem: Some(SmolStr::new("eco_a")),
            ..PackMeta::default()
        },
        runtime: RuntimeRules {
            stdlib_prefixes: vec![SmolStr::new("fs"), SmolStr::new("node:")],
            ..RuntimeRules::default()
        },
        ..RulePack::default()
    }]);
    assert!(rt_overlay.is_stdlib(Some("eco_a"), "fs"));
    assert!(rt_overlay.is_stdlib(Some("eco_a"), "fs/promises"));
    assert!(rt_overlay.is_stdlib(Some("eco_a"), "fs.path"));
    assert!(rt_overlay.is_stdlib(Some("eco_a"), "fs::io"));
    assert!(rt_overlay.is_stdlib(Some("eco_a"), "fs:x"));
    assert!(!rt_overlay.is_stdlib(Some("eco_a"), "fs-extra"));
    assert!(rt_overlay.is_stdlib(Some("eco_a"), "node:fs"));

    // 5. `FindingId::derive` disambiguates `Subject` variants
    let id_unit = FindingId::derive(
        Check::Metric,
        Some("r1"),
        &kndo_model::Subject::Unit {
            unit: SmolStr::new("web"),
        },
    );
    let id_dir = FindingId::derive(
        Check::Metric,
        Some("r1"),
        &kndo_model::Subject::Dir {
            path: ProjectPath::new("web"),
        },
    );
    let id_file = FindingId::derive(
        Check::Metric,
        Some("r1"),
        &kndo_model::Subject::File {
            path: ProjectPath::new("web"),
        },
    );
    let id_repo = FindingId::derive(Check::Metric, Some("r1"), &kndo_model::Subject::Repo);
    let id_dir_repo = FindingId::derive(
        Check::Metric,
        Some("r1"),
        &kndo_model::Subject::Dir {
            path: ProjectPath::new("repo"),
        },
    );
    let unique_ids: std::collections::HashSet<_> = [id_unit, id_dir, id_file, id_repo, id_dir_repo]
        .into_iter()
        .collect();
    assert_eq!(unique_ids.len(), 5);

    // 6. `ext_only` Production file + `Test` file in same unit must NOT emit `TestOnly`
    let mut g_ext = empty_graph();
    g_ext.units.push(UnitSpec {
        name: SmolStr::new("app"),
        ecosystem: SmolStr::new("eco_a"),
        kind: UnitKind::Executable,
        root_dir: ProjectPath::new("app"),
        source_roots: Vec::new(),
        excludes: Vec::new(),
        entries: vec![ProjectPath::new("app/main.src")],
        surface: ApiSurface::Private,
        subpackage_separator: None,
        module_path: None,
        dependencies: Vec::new(),
        tool_invocations: Vec::new(),
        friends: Vec::new(),
        role: ManifestRole::Primary,
        dep_policy: WorkspaceDepPolicy::StrictPerUnit,
    });
    g_ext.units.push(UnitSpec {
        name: SmolStr::new("lib"),
        ecosystem: SmolStr::new("eco_a"),
        kind: UnitKind::Library,
        root_dir: ProjectPath::new("lib"),
        source_roots: Vec::new(),
        excludes: Vec::new(),
        entries: Vec::new(),
        surface: ApiSurface::Private,
        subpackage_separator: None,
        module_path: None,
        dependencies: Vec::new(),
        tool_invocations: Vec::new(),
        friends: Vec::new(),
        role: ManifestRole::Primary,
        dep_policy: WorkspaceDepPolicy::StrictPerUnit,
    });
    let mut sem_ext = sem;
    sem_ext.cross_import_extensions = true;
    sem_ext.co_compiles_namespace = true;
    let f_app = make_file(
        0,
        "app/main.src",
        Some(0),
        FileRole::Production,
        sem_ext,
        vec![],
    );
    let f_test = make_file(
        1,
        "lib/a_test.src",
        Some(1),
        FileRole::Test,
        sem_ext,
        vec![],
    );
    let mut ext_m = make_sym(
        "ext_m",
        SymbolKind::Method,
        Visibility::Unit,
        Span::new(0, 20),
    );
    ext_m.owner_type = Some(TypeExpr::builtin("ExtType"));
    let f_ext_only = make_file(
        2,
        "lib/ext_only.src",
        Some(1),
        FileRole::Production,
        sem_ext,
        vec![ext_m],
    );
    add_file(&mut g_ext, f_app);
    add_file(&mut g_ext, f_test);
    add_file(&mut g_ext, f_ext_only);
    let liv_ext = compute_liveness(&g_ext, &[]);
    let to_res = test_only(
        &g_ext,
        &liv_ext,
        &compute_unused_code(&g_ext, &liv_ext, &[]),
        &[],
    );
    assert!(
        to_res.is_empty(),
        "Production ext_only sharing unit with Test file must not get TestOnly: {to_res:?}"
    );

    // 7 & 8. `forbid_calls` overloaded callers `nth` uniqueness + `::` on `Receiver::Type`
    let mut g_calls = empty_graph();
    let h1 = make_sym(
        "handler",
        SymbolKind::Function,
        Visibility::Exported,
        Span::new(0, 40),
    );
    let h2 = make_sym(
        "handler",
        SymbolKind::Function,
        Visibility::Exported,
        Span::new(50, 90),
    );
    let mut f_calls = make_file(
        0,
        "src/calls.src",
        None,
        FileRole::Production,
        sem,
        vec![h1, h2],
    );
    for (enc, span) in [
        (DeclIdx(0), Span::new(10, 20)),
        (DeclIdx(0), Span::new(25, 35)),
        (DeclIdx(1), Span::new(60, 75)),
    ] {
        f_calls.ir.references.push(Reference {
            name: SmolStr::new("bar"),
            kind: RefKind::Call,
            receiver: Receiver::Type(TypeExpr::named("Foo")),
            enclosing: Some(enc),
            local_target: None,
            via_import: None,
            arity: None,
            span,
        });
        f_calls.ref_resolutions.push(Resolution::External);
    }
    add_file(&mut g_calls, f_calls);
    let call_pack = RulePack {
        pack: PackMeta {
            id: SmolStr::new("call-pack"),
            ecosystem: Some(SmolStr::new("eco_a")),
            ..PackMeta::default()
        },
        patterns: vec![PatternRule {
            id: SmolStr::new("no-foo-bar"),
            description: None,
            severity: Severity::Warning,
            scope: Vec::new(),
            roles: Vec::new(),
            forbid_calls: vec![CallMatcher::Name(SmolStr::new("Foo::bar"))],
            match_symbol: None,
            require: None,
            forbid_extensions: Vec::new(),
            max_name_len: None,
        }],
        overrides: OverrideRules {
            disable_checks: vec![Check::Unused],
            ..OverrideRules::default()
        },
        ..RulePack::default()
    };
    let rep_calls = run_checks(&g_calls, &CheckOptions::default().with_pack(call_pack));
    let matched_calls: Vec<_> = rep_calls
        .findings
        .iter()
        .filter(|f| f.rule_id.as_deref() == Some("no-foo-bar"))
        .collect();
    assert_eq!(matched_calls.len(), 3, "got {matched_calls:?}");
    let unique_call_ids: std::collections::HashSet<_> =
        matched_calls.iter().map(|f| f.id.clone()).collect();
    assert_eq!(
        unique_call_ids.len(),
        3,
        "overloaded callers must produce 3 distinct FindingIds: {matched_calls:?}"
    );
}

#[test]
fn fn1_scoped_ambiguous_names_respects_units_visibility_ecosystems_and_modes() {
    use kndo_analyze::{duplicate, internal_only};

    let mut g = empty_graph();
    let sem_a = eco_a_semantics(false, VisibilityModel::ExplicitExport);
    let sem_b = LanguageSemantics {
        ecosystem: Some("eco_b"),
        visibility_model: VisibilityModel::ExplicitExport,
        ..LanguageSemantics::default()
    };

    // Units:
    // 0: `unit_a` (eco_a, Entry, no dependency on `unit_b`)
    // 1: `unit_b` (eco_a, Library, depended on by `unit_c`)
    // 2: `unit_c` (eco_a, Executable, depends on `unit_b`)
    // 3: `unit_eco_b` (eco_b, Executable)
    g.units.push(UnitSpec {
        name: SmolStr::new("unit_a"),
        ecosystem: SmolStr::new("eco_a"),
        kind: UnitKind::Executable,
        root_dir: ProjectPath::new("ua"),
        source_roots: Vec::new(),
        excludes: Vec::new(),
        entries: vec![ProjectPath::new("ua/main.src")],
        surface: ApiSurface::Private,
        subpackage_separator: None,
        module_path: None,
        dependencies: Vec::new(),
        tool_invocations: Vec::new(),
        friends: Vec::new(),
        role: ManifestRole::Primary,
        dep_policy: WorkspaceDepPolicy::StrictPerUnit,
    });
    g.units.push(UnitSpec {
        name: SmolStr::new("unit_b"),
        ecosystem: SmolStr::new("eco_a"),
        kind: UnitKind::Library,
        root_dir: ProjectPath::new("ub"),
        source_roots: Vec::new(),
        excludes: Vec::new(),
        entries: vec![ProjectPath::new("ub/index.src")],
        surface: ApiSurface::Private,
        subpackage_separator: None,
        module_path: None,
        dependencies: Vec::new(),
        tool_invocations: Vec::new(),
        friends: Vec::new(),
        role: ManifestRole::Primary,
        dep_policy: WorkspaceDepPolicy::StrictPerUnit,
    });
    g.units.push(UnitSpec {
        name: SmolStr::new("unit_c"),
        ecosystem: SmolStr::new("eco_a"),
        kind: UnitKind::Executable,
        root_dir: ProjectPath::new("uc"),
        source_roots: Vec::new(),
        excludes: Vec::new(),
        entries: vec![ProjectPath::new("uc/main.src")],
        surface: ApiSurface::Private,
        subpackage_separator: None,
        module_path: None,
        dependencies: vec![DependencySpec {
            name: SmolStr::new("unit_b"),
            import_names: Vec::new(),
            version: None,
            scope: DepScope::Runtime,
            is_workspace_local: true,
        }],
        tool_invocations: Vec::new(),
        friends: Vec::new(),
        role: ManifestRole::Primary,
        dep_policy: WorkspaceDepPolicy::StrictPerUnit,
    });
    g.units.push(UnitSpec {
        name: SmolStr::new("unit_eco_b"),
        ecosystem: SmolStr::new("eco_b"),
        kind: UnitKind::Executable,
        root_dir: ProjectPath::new("ueb"),
        source_roots: Vec::new(),
        excludes: Vec::new(),
        entries: vec![ProjectPath::new("ueb/main.src")],
        surface: ApiSurface::Private,
        subpackage_separator: None,
        module_path: None,
        dependencies: Vec::new(),
        tool_invocations: Vec::new(),
        friends: Vec::new(),
        role: ManifestRole::Primary,
        dep_policy: WorkspaceDepPolicy::StrictPerUnit,
    });

    // File 0 (`ua/main.src`): live entry in `unit_a` with ambiguous bare `isoHelper`,
    // ambiguous member `x.isoMember()`, ambiguous `x.depExportedMember()`, ambiguous `ecoShared()`,
    // and ambiguous `sameFileOnlyExport()`.
    let mut f_ua = make_file(
        0,
        "ua/main.src",
        Some(0),
        FileRole::Production,
        sem_a,
        vec![make_sym(
            "main",
            SymbolKind::Function,
            Visibility::Exported,
            Span::new(0, 100),
        )],
    );
    f_ua.ir.references = vec![
        Reference {
            name: SmolStr::new("isoHelper"),
            kind: RefKind::Call,
            enclosing: Some(DeclIdx(0)),
            receiver: Receiver::None,
            arity: Some(0),
            local_target: None,
            via_import: None,
            span: Span::new(10, 20),
        },
        Reference {
            name: SmolStr::new("isoMember"),
            kind: RefKind::Call,
            enclosing: Some(DeclIdx(0)),
            receiver: Receiver::Unknown,
            arity: Some(0),
            local_target: None,
            via_import: None,
            span: Span::new(22, 32),
        },
        Reference {
            name: SmolStr::new("ecoShared"),
            kind: RefKind::Call,
            enclosing: Some(DeclIdx(0)),
            receiver: Receiver::None,
            arity: Some(0),
            local_target: None,
            via_import: None,
            span: Span::new(34, 44),
        },
        // Ambiguous `internalSym` in `ua/main.src` itself must NOT suppress `internal_only` for `internalSym` in `ua/other.src` vs same-file!
        Reference {
            name: SmolStr::new("selfAmbigExport"),
            kind: RefKind::Call,
            enclosing: Some(DeclIdx(0)),
            receiver: Receiver::None,
            arity: Some(0),
            local_target: None,
            via_import: None,
            span: Span::new(46, 62),
        },
    ];
    let ambig = || Resolution::Ambiguous {
        reason: kndo_model::AmbiguityReason::UnresolvedName,
        candidates: smallvec::SmallVec::new(),
    };

    f_ua.ref_resolutions = vec![ambig(); 4];

    // File 1 (`ub/index.src`): live entry in `unit_b` + `ub/decls.src` (imported by `ub/index.src`)
    // containing:
    // - `isoHelper` (Exported, unused — must NOT be suppressed by `unit_a`)
    // - `Bag` (Exported, live) + `Bag.isoMember` (Exported, unused — must NOT be suppressed by `unit_a`)
    // - `Bag.depExportedMember` (Exported, unused — MUST be suppressed by `unit_c` which depends on `unit_b`)
    // - `depExportedFn` (Exported, unused — MUST be suppressed by `unit_c`)
    // - `filePrivHelper` (Visibility::File, unused — must NOT be suppressed by cross-file `ub/caller.src`)
    // - `prodTestOnly` (Exported, used only by test file `ub/unit_test.src`, which also has ambiguous `prodTestOnly` — must STILL get `TestOnly`!)
    // - `selfAmbigInternal` (Exported, used only inside `ub/decls.src`, and `ub/decls.src` has ambiguous `selfAmbigInternal` — must STILL get `InternalOnly`!)
    let mut f_ub_entry = make_file(
        1,
        "ub/index.src",
        Some(1),
        FileRole::Production,
        sem_a,
        vec![make_sym(
            "keepAlive",
            SymbolKind::Function,
            Visibility::Exported,
            Span::new(0, 30),
        )],
    );
    f_ub_entry.ir.imports.push(Import {
        specifier: SmolStr::new("./decls"),
        shape: ImportShape::SideEffect,
        timing: ImportTiming::Load,
        span: Span::new(0, 10),
    });
    f_ub_entry
        .import_resolutions
        .push(ImportResolution::Files(smallvec::smallvec![FileId(2)]));

    let mut bag_sym = make_sym(
        "Bag",
        SymbolKind::Type,
        Visibility::Exported,
        Span::new(0, 10),
    );
    bag_sym.visibility = Visibility::Exported;
    let mut bag_iso_member = make_sym(
        "isoMember",
        SymbolKind::Method,
        Visibility::Exported,
        Span::new(12, 24),
    );
    bag_iso_member.owner = Some(DeclIdx(0));
    let mut bag_dep_member = make_sym(
        "depExportedMember",
        SymbolKind::Method,
        Visibility::Exported,
        Span::new(26, 40),
    );
    bag_dep_member.owner = Some(DeclIdx(0));
    let mut file_priv_same_unit = make_sym(
        "filePrivSameUnit",
        SymbolKind::Function,
        Visibility::File,
        Span::new(42, 60),
    );
    file_priv_same_unit.visibility = Visibility::File;
    let mut f_ub_decls = make_file(
        2,
        "ub/decls.src",
        Some(1),
        FileRole::Production,
        sem_a,
        vec![
            bag_sym,        // 0
            bag_iso_member, // 1
            bag_dep_member, // 2
            make_sym(
                "isoHelper",
                SymbolKind::Function,
                Visibility::Exported,
                Span::new(62, 80),
            ), // 3
            make_sym(
                "depExportedFn",
                SymbolKind::Function,
                Visibility::Exported,
                Span::new(82, 100),
            ), // 4
            file_priv_same_unit, // 5
            make_sym(
                "prodTestOnly",
                SymbolKind::Function,
                Visibility::Exported,
                Span::new(102, 120),
            ), // 6
            make_sym(
                "selfAmbigInternal",
                SymbolKind::Function,
                Visibility::Exported,
                Span::new(122, 145),
            ), // 7
            make_sym(
                "useInternal",
                SymbolKind::Function,
                Visibility::Exported,
                Span::new(146, 170),
            ), // 8
        ],
    );
    // Same-file ambiguous call with name `selfAmbigInternal` must NOT suppress `InternalOnly` (`cross_file_only = true`)
    f_ub_decls.ir.references.push(Reference {
        name: SmolStr::new("selfAmbigInternal"),
        kind: RefKind::Call,
        enclosing: Some(DeclIdx(8)),
        receiver: Receiver::None,
        arity: Some(0),
        local_target: None,
        via_import: None,
        span: Span::new(166, 170),
    });
    f_ub_decls.ref_resolutions.push(ambig());

    // File 3 (`ub/caller.src`): live in `unit_b`, has ambiguous `filePrivSameUnit()` (must NOT suppress `Visibility::File` in `ub/decls.src`!)
    let mut f_ub_caller = make_file(
        3,
        "ub/caller.src",
        Some(1),
        FileRole::Production,
        sem_a,
        vec![make_sym(
            "caller",
            SymbolKind::Function,
            Visibility::Exported,
            Span::new(0, 40),
        )],
    );
    f_ub_caller.ir.references.push(Reference {
        name: SmolStr::new("filePrivSameUnit"),
        kind: RefKind::Call,
        enclosing: Some(DeclIdx(0)),
        receiver: Receiver::None,
        arity: Some(0),
        local_target: None,
        via_import: None,
        span: Span::new(10, 25),
    });
    f_ub_caller.ref_resolutions.push(ambig());

    // File 4 (`ub/unit_test.src`): `FileRole::Test` in `unit_b`: calls `prodTestOnly` cleanly AND has ambiguous `prodTestOnly` (test-only ambiguity must NOT suppress `TestOnly`!)
    let mut f_ub_test = make_file(
        4,
        "ub/unit_test.src",
        Some(1),
        FileRole::Test,
        sem_a,
        vec![make_sym(
            "test_case",
            SymbolKind::Function,
            Visibility::File,
            Span::new(0, 40),
        )],
    );
    f_ub_test.ir.references.push(Reference {
        name: SmolStr::new("prodTestOnly"),
        kind: RefKind::Call,
        enclosing: Some(DeclIdx(0)),
        receiver: Receiver::None,
        arity: Some(0),
        local_target: None,
        via_import: None,
        span: Span::new(20, 35),
    });
    f_ub_test.ref_resolutions.push(ambig());

    // File 5 (`uc/main.src`): live entry in `unit_c` (depends on `unit_b`), has ambiguous `depExportedFn()` and `r.depExportedMember()`
    let mut f_uc = make_file(
        5,
        "uc/main.src",
        Some(2),
        FileRole::Production,
        sem_a,
        vec![make_sym(
            "main",
            SymbolKind::Function,
            Visibility::Exported,
            Span::new(0, 60),
        )],
    );
    f_uc.ir.references = vec![
        Reference {
            name: SmolStr::new("depExportedFn"),
            kind: RefKind::Call,
            enclosing: Some(DeclIdx(0)),
            receiver: Receiver::None,
            arity: Some(0),
            local_target: None,
            via_import: None,
            span: Span::new(10, 25),
        },
        Reference {
            name: SmolStr::new("depExportedMember"),
            kind: RefKind::Call,
            enclosing: Some(DeclIdx(0)),
            receiver: Receiver::Unknown,
            arity: Some(0),
            local_target: None,
            via_import: None,
            span: Span::new(28, 48),
        },
    ];
    f_uc.ref_resolutions = vec![ambig(); 2];

    // File 6 (`ueb/main.src`) & File 7 (`ueb/decls.src`): live in `unit_eco_b` (`eco_b`), declares unused `ecoShared` (must NOT be suppressed by `eco_a` ambiguity!)
    let f_ueb = make_file(
        6,
        "ueb/main.src",
        Some(3),
        FileRole::Production,
        sem_b,
        vec![make_sym(
            "entryB",
            SymbolKind::Function,
            Visibility::Exported,
            Span::new(0, 20),
        )],
    );
    let f_ueb_decls = make_file(
        7,
        "ueb/decls.src",
        Some(3),
        FileRole::Production,
        sem_b,
        vec![
            make_sym(
                "usedB",
                SymbolKind::Function,
                Visibility::Exported,
                Span::new(0, 20),
            ),
            make_sym(
                "ecoShared",
                SymbolKind::Function,
                Visibility::Exported,
                Span::new(22, 40),
            ),
        ],
    );

    add_file(&mut g, f_ua);
    add_file(&mut g, f_ub_entry);
    add_file(&mut g, f_ub_decls);
    add_file(&mut g, f_ub_caller);
    add_file(&mut g, f_ub_test);
    add_file(&mut g, f_uc);
    add_file(&mut g, f_ueb);
    add_file(&mut g, f_ueb_decls);
    add_edge(
        &mut g,
        FileId(6),
        Some(SymbolId::new(FileId(6), DeclIdx(0))),
        SymbolId::new(FileId(7), DeclIdx(0)),
        RefKind::Call,
        "usedB",
        Span::new(5, 10),
    );
    add_edge(
        &mut g,
        FileId(1),
        Some(SymbolId::new(FileId(1), DeclIdx(0))),
        SymbolId::new(FileId(2), DeclIdx(0)),
        RefKind::Type,
        "Bag",
        Span::new(5, 8),
    );
    add_edge(
        &mut g,
        FileId(1),
        Some(SymbolId::new(FileId(1), DeclIdx(0))),
        SymbolId::new(FileId(2), DeclIdx(8)),
        RefKind::Call,
        "useInternal",
        Span::new(10, 20),
    );
    add_edge(
        &mut g,
        FileId(1),
        Some(SymbolId::new(FileId(1), DeclIdx(0))),
        SymbolId::new(FileId(3), DeclIdx(0)),
        RefKind::Call,
        "caller",
        Span::new(22, 28),
    );
    add_edge(
        &mut g,
        FileId(2),
        Some(SymbolId::new(FileId(2), DeclIdx(8))),
        SymbolId::new(FileId(2), DeclIdx(7)),
        RefKind::Call,
        "selfAmbigInternal",
        Span::new(150, 165),
    );
    add_edge(
        &mut g,
        FileId(4),
        Some(SymbolId::new(FileId(4), DeclIdx(0))),
        SymbolId::new(FileId(2), DeclIdx(6)),
        RefKind::Call,
        "prodTestOnly",
        Span::new(5, 18),
    );
    wire_hierarchy(&mut g);

    let liv = compute_liveness(&g, &[]);
    let unused_res = compute_unused_code(&g, &liv, &[]).findings().to_vec();
    let unused_names: Vec<String> = unused_res.iter().map(|f| f.subject.render()).collect();

    assert!(
        unused_names.contains(&"ub/decls.src#isoHelper".to_string()),
        "unrelated unit ambiguity must NOT suppress `isoHelper`: {unused_names:?}"
    );
    assert!(
        unused_names.contains(&"ub/decls.src#Bag.isoMember".to_string()),
        "unrelated unit member ambiguity must NOT suppress `Bag.isoMember`: {unused_names:?}"
    );
    assert!(
        unused_names.contains(&"ub/decls.src#filePrivSameUnit".to_string()),
        "cross-file ambiguity must NOT suppress `Visibility::File` symbol: {unused_names:?}"
    );
    assert!(
        unused_names.contains(&"ueb/decls.src#ecoShared".to_string()),
        "different ecosystem ambiguity must NOT suppress `ecoShared`: {unused_names:?}"
    );
    assert!(
        !unused_names.contains(&"ub/decls.src#depExportedFn".to_string()),
        "dependent unit `unit_c` bare ambiguity MUST suppress `depExportedFn`: {unused_names:?}"
    );
    assert!(
        !unused_names.contains(&"ub/decls.src#Bag.depExportedMember".to_string()),
        "dependent unit `unit_c` member ambiguity MUST suppress `Bag.depExportedMember`: {unused_names:?}"
    );

    let test_only_res = test_only(&g, &liv, &compute_unused_code(&g, &liv, &[]), &[]);
    assert!(
        test_only_res
            .iter()
            .any(|f| f.subject.render() == "ub/decls.src#prodTestOnly"),
        "test-only ambiguity must NOT suppress `TestOnly` check: {test_only_res:?}"
    );

    let internal_res = internal_only(&g, &liv, &compute_unused_code(&g, &liv, &[]), &[]);
    assert!(
        internal_res
            .iter()
            .any(|f| f.subject.render() == "ub/decls.src#selfAmbigInternal"),
        "same-file ambiguity must NOT suppress `InternalOnly` (`cross_file_only = true`): {internal_res:?}"
    );

    // Quick sanity check that `duplicate` is exported from `kndo_analyze`
    let _ = duplicate(&g, &liv, &compute_unused_code(&g, &liv, &[]));
}

#[test]
fn fp18_duplicate_exempts_witnesses_test_roots_and_short_linear_wrappers() {
    use kndo_analyze::duplicate;

    let mut g = empty_graph();
    let sem = eco_a_semantics(false, VisibilityModel::ExplicitExport);

    // Shared clone fingerprints
    const FP_SHORT_LINEAR: u64 = 111;
    const FP_SHORT_BRANCHING: u64 = 222;
    const FP_LONG_WITNESS: u64 = 333;
    const FP_LONG_TEST_ROOT: u64 = 444;
    const FP_LONG_GENUINE: u64 = 555;

    let mk_callable = |name: &str, kind: SymbolKind, fp: u64, lines: u32, cc: u16| {
        let mut s = make_sym(name, kind, Visibility::Exported, Span::new(0, 10));
        s.body_fingerprint = Some(fp);
        s.body_lines = lines;
        s.cyclomatic = cc;
        s
    };

    // File 0 (`src/a.src`):
    // 0: short linear A (10 lines, cc=1) -> EXEMPT
    // 1: short branching A (9 lines, cc=3) -> KEPT
    // 2: TraitA (Interface) + 3: impl_m
    // 4: TypeA (struct) + 5: TypeA.witness_m (Implements) -> EXEMPT
    // 6: tests_mod (TestRoot marker) + 7: helper_in_test_mod -> EXEMPT
    // 8: genuine_long_a (20 lines, cc=1) -> KEPT
    let mut s_trait_m = mk_callable("doWork", SymbolKind::Method, FP_LONG_WITNESS, 20, 2);
    s_trait_m.owner = Some(DeclIdx(2));
    let mut s_type_a_m = mk_callable("doWork", SymbolKind::Method, FP_LONG_WITNESS, 20, 2);
    s_type_a_m.owner = Some(DeclIdx(4));
    let mut s_test_mod = make_sym(
        "tests",
        SymbolKind::Module,
        Visibility::File,
        Span::new(100, 200),
    );
    s_test_mod.markers.push(Marker {
        name: SmolStr::new("test_mod_marker"),
        args: None,
        span: Span::new(100, 105),
    });
    let mut s_test_helper = mk_callable("setup_a", SymbolKind::Function, FP_LONG_TEST_ROOT, 20, 2);
    s_test_helper.owner = Some(DeclIdx(6));

    let mut f_a = make_file(
        0,
        "src/a.src",
        None,
        FileRole::Production,
        sem,
        vec![
            mk_callable("wrapA", SymbolKind::Function, FP_SHORT_LINEAR, 10, 1), // 0
            mk_callable("branchA", SymbolKind::Function, FP_SHORT_BRANCHING, 9, 3), // 1
            make_sym(
                "Iface",
                SymbolKind::Interface,
                Visibility::Exported,
                Span::new(20, 30),
            ), // 2
            s_trait_m,                                                          // 3
            make_sym(
                "TypeA",
                SymbolKind::Type,
                Visibility::Exported,
                Span::new(40, 50),
            ), // 4
            s_type_a_m,                                                         // 5
            s_test_mod,                                                         // 6
            s_test_helper,                                                      // 7
            mk_callable("longA", SymbolKind::Function, FP_LONG_GENUINE, 20, 1), // 8
        ],
    );
    f_a.ir.relations.push(Relation {
        from: DeclIdx(5),
        kind: RelationKind::Implements,
        target: TypeExpr::named("Iface"),
        span: Span::new(40, 50),
    });

    // File 1 (`src/b.src`): counterparts
    let mut s_type_b_m = mk_callable("doWork", SymbolKind::Method, FP_LONG_WITNESS, 20, 2);
    s_type_b_m.owner = Some(DeclIdx(2));
    let mut s_test_fn = mk_callable("setup_b", SymbolKind::Function, FP_LONG_TEST_ROOT, 20, 2);
    s_test_fn.markers.push(Marker {
        name: SmolStr::new("test_mod_marker"),
        args: None,
        span: Span::new(200, 205),
    });

    let mut f_b = make_file(
        1,
        "src/b.src",
        None,
        FileRole::Production,
        sem,
        vec![
            mk_callable("wrapB", SymbolKind::Function, FP_SHORT_LINEAR, 10, 1), // 0
            mk_callable("branchB", SymbolKind::Function, FP_SHORT_BRANCHING, 9, 3), // 1
            make_sym(
                "TypeB",
                SymbolKind::Type,
                Visibility::Exported,
                Span::new(40, 50),
            ), // 2
            s_type_b_m,                                                         // 3
            s_test_fn,                                                          // 4
            mk_callable("longB", SymbolKind::Function, FP_LONG_GENUINE, 20, 1), // 5
        ],
    );
    f_b.ir.relations.push(Relation {
        from: DeclIdx(3),
        kind: RelationKind::Implements,
        target: TypeExpr::named("Iface"),
        span: Span::new(40, 50),
    });

    add_file(&mut g, f_a);
    add_file(&mut g, f_b);
    wire_hierarchy(&mut g);

    let pack = RulePack {
        pack: PackMeta {
            id: SmolStr::new("fp18-test"),
            ..PackMeta::default()
        },
        liveness: vec![LivenessRule {
            id: SmolStr::new("test-mod-root"),
            trigger: RuleTrigger::Marker(SmolStr::new("test_mod_marker")),
            effect: RuleEffect::TestRoot,
            roles: Vec::new(),
        }],
        ..RulePack::default()
    };

    let liv = compute_liveness(&g, &[pack]);
    let dups = duplicate(&g, &liv, &UnusedCode::default());
    let subjects: Vec<String> = dups.iter().map(|f| f.subject.render()).collect();

    assert_eq!(
        subjects,
        vec![
            "src/b.src#branchB".to_string(),
            "src/b.src#longB".to_string()
        ],
        "expected ONLY branching <15-line clone `branchB` and >=15-line linear clone `longB` to be flagged, got {subjects:?}"
    );
}
