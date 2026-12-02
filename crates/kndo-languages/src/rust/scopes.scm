; Lexical scopes in Rust
(function_item) @scope
(closure_expression) @scope
(block) @scope
(if_expression) @scope
(match_arm) @scope
(for_expression) @scope
(while_expression) @scope
(loop_expression) @scope
(impl_item) @scope
(trait_item) @scope

; Function & method parameters
(parameter
  pattern: (identifier) @bind.name
  type: (_) @bind.type)

(parameter
  pattern: (mut_pattern (identifier) @bind.name)
  type: (_) @bind.type)

; Local `let` bindings (typed & inferred from initializer)
(let_declaration
  pattern: (identifier) @bind.name
  type: (_)? @bind.type
  value: (_)? @bind.init)

(let_declaration
  pattern: (mut_pattern (identifier) @bind.name)
  type: (_)? @bind.type
  value: (_)? @bind.init)

; `if let` / `while let` bindings (carry `@bind.init` so RHS is evaluated before binding enters scope)
(let_condition
  pattern: (identifier) @bind.name
  value: (_) @bind.init)

(let_condition
  pattern: (mut_pattern (identifier) @bind.name)
  value: (_) @bind.init)

(let_condition
  pattern: (tuple_struct_pattern (identifier) @bind.name)
  value: (_) @bind.init)

(let_condition
  pattern: (tuple_struct_pattern (mut_pattern (identifier) @bind.name))
  value: (_) @bind.init)

(let_condition
  pattern: (tuple_pattern (identifier) @bind.name)
  value: (_) @bind.init)

(let_condition
  pattern: (struct_pattern (field_pattern (shorthand_field_identifier) @bind.name))
  value: (_) @bind.init)

(let_condition
  pattern: (struct_pattern (field_pattern pattern: (identifier) @bind.name))
  value: (_) @bind.init)

; Destructured `let` declarations (carry `@bind.init` so RHS is evaluated before bindings enter scope)
(let_declaration
  pattern: (tuple_pattern (identifier) @bind.name)
  value: (_)? @bind.init)

(let_declaration
  pattern: (tuple_struct_pattern (identifier) @bind.name)
  value: (_)? @bind.init)

(let_declaration
  pattern: (struct_pattern (field_pattern (shorthand_field_identifier) @bind.name))
  value: (_)? @bind.init)

(let_declaration
  pattern: (struct_pattern (field_pattern pattern: (identifier) @bind.name))
  value: (_)? @bind.init)

; Destructured tuple / tuple-struct / reference / struct / match-arm binders
(reference_pattern
  (identifier) @bind.name)

(reference_pattern
  (mut_pattern (identifier) @bind.name))

(tuple_pattern
  (identifier) @bind.name)

(tuple_struct_pattern
  (identifier) @bind.name)

(tuple_struct_pattern
  (mut_pattern (identifier) @bind.name))

(struct_pattern
  (field_pattern
    pattern: (identifier) @bind.name))

(struct_pattern
  (field_pattern
    (shorthand_field_identifier) @bind.name))

; For-loop binders (carry iterable so element types propagate via ElementOf)
(for_expression
  pattern: (identifier) @bind.name
  value: (_) @bind.iter)

(for_expression
  pattern: (mut_pattern (identifier) @bind.name)
  value: (_) @bind.iter)

(for_expression
  pattern: (reference_pattern (identifier) @bind.name)
  value: (_) @bind.iter)

; Closure parameters
(closure_parameters
  (identifier) @bind.name)

(closure_parameters
  (parameter
    pattern: (identifier) @bind.name
    type: (_)? @bind.type))

; Generic type parameters (with optional trait bounds, e.g. `<S: Serializer>`, `<M: Matcher>`)
(type_parameter
  name: (type_identifier) @bind.name
  bounds: (trait_bounds)? @bind.type)

(where_predicate
  left: (type_identifier) @bind.name
  bounds: (trait_bounds) @bind.type)
