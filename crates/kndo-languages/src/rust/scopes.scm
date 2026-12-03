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

; `if let` / `while let` bindings (carry RHS so binding enters scope after RHS)
(let_condition
  pattern: (identifier) @bind.name
  value: (_) @bind.init)

(let_condition
  pattern: (mut_pattern (identifier) @bind.name)
  value: (_) @bind.init)

(let_condition
  pattern: (ref_pattern (identifier) @bind.name)
  value: (_) @bind.init)

(let_condition
  pattern: (ref_pattern (mut_pattern (identifier) @bind.name))
  value: (_) @bind.init)

; `if let Some(x) = expr` / `Ok(x)` / `Err(x)` unwraps the container element type via `@bind.iter`
((let_condition
  pattern: (tuple_struct_pattern
    type: (identifier) @_ctor
    (identifier) @bind.name)
  value: (_) @bind.iter)
 (#match? @_ctor "^(Some|Ok|Err)$"))

((let_condition
  pattern: (tuple_struct_pattern
    type: (identifier) @_ctor
    (mut_pattern (identifier) @bind.name))
  value: (_) @bind.iter)
 (#match? @_ctor "^(Some|Ok|Err)$"))

((let_condition
  pattern: (tuple_struct_pattern
    type: (identifier) @_ctor
    (ref_pattern (identifier) @bind.name))
  value: (_) @bind.iter)
 (#match? @_ctor "^(Some|Ok|Err)$"))

((let_condition
  pattern: (tuple_struct_pattern
    type: (identifier) @_ctor
    (ref_pattern (mut_pattern (identifier) @bind.name)))
  value: (_) @bind.iter)
 (#match? @_ctor "^(Some|Ok|Err)$"))

; `if let Enum::Variant(x) = expr` binds payload type from `Enum::Variant` and scopes past RHS
(let_condition
  pattern: (tuple_struct_pattern
    type: (scoped_identifier) @bind.init
    (identifier) @bind.name)
  value: (_) @bind.iter)

(let_condition
  pattern: (tuple_struct_pattern
    type: (scoped_identifier) @bind.init
    (mut_pattern (identifier) @bind.name))
  value: (_) @bind.iter)

(let_condition
  pattern: (tuple_struct_pattern
    type: (scoped_identifier) @bind.init
    (ref_pattern (identifier) @bind.name))
  value: (_) @bind.iter)

(let_condition
  pattern: (tuple_struct_pattern
    type: (scoped_identifier) @bind.init
    (ref_pattern (mut_pattern (identifier) @bind.name)))
  value: (_) @bind.iter)

(let_condition
  pattern: (tuple_pattern (identifier) @bind.name)
  value: (_) @bind.init)

(let_condition
  pattern: (struct_pattern
    (field_pattern name: (shorthand_field_identifier) @bind.name @bind.init))
  value: (_) @bind.iter)

(let_condition
  pattern: (struct_pattern
    (field_pattern
      name: (field_identifier) @bind.init
      pattern: (identifier) @bind.name))
  value: (_) @bind.iter)

(let_condition
  pattern: (struct_pattern
    (field_pattern
      name: (field_identifier) @bind.init
      pattern: (mut_pattern (identifier) @bind.name)))
  value: (_) @bind.iter)

(let_condition
  pattern: (struct_pattern
    (field_pattern
      name: (field_identifier) @bind.init
      pattern: (ref_pattern (identifier) @bind.name)))
  value: (_) @bind.iter)

; Destructured `let` / `let ... else` declarations
; Positional tuple destructuring `let (a, b) = (e1, e2)` binds each element to its matching expression
(let_declaration
  pattern: (tuple_pattern . (identifier) @bind.name)
  value: (tuple_expression . (_) @bind.init))

(let_declaration
  pattern: (tuple_pattern . (mut_pattern (identifier) @bind.name))
  value: (tuple_expression . (_) @bind.init))

(let_declaration
  pattern: (tuple_pattern . (_) (identifier) @bind.name)
  value: (tuple_expression . (_) (_) @bind.init))

(let_declaration
  pattern: (tuple_pattern . (_) (mut_pattern (identifier) @bind.name))
  value: (tuple_expression . (_) (_) @bind.init))

(let_declaration
  pattern: (tuple_pattern (identifier) @bind.name)
  value: (_)? @bind.init)

((let_declaration
  pattern: (tuple_struct_pattern
    type: (identifier) @_ctor
    (identifier) @bind.name)
  value: (_) @bind.iter)
 (#match? @_ctor "^(Some|Ok|Err)$"))

((let_declaration
  pattern: (tuple_struct_pattern
    type: (identifier) @_ctor
    (mut_pattern (identifier) @bind.name))
  value: (_) @bind.iter)
 (#match? @_ctor "^(Some|Ok|Err)$"))

((let_declaration
  pattern: (tuple_struct_pattern
    type: (identifier) @_ctor
    (ref_pattern (identifier) @bind.name))
  value: (_) @bind.iter)
 (#match? @_ctor "^(Some|Ok|Err)$"))

((let_declaration
  pattern: (tuple_struct_pattern
    type: (identifier) @_ctor
    (ref_pattern (mut_pattern (identifier) @bind.name)))
  value: (_) @bind.iter)
 (#match? @_ctor "^(Some|Ok|Err)$"))

(let_declaration
  pattern: (tuple_struct_pattern
    type: (scoped_identifier) @bind.init
    (identifier) @bind.name)
  value: (_)? @bind.iter)

(let_declaration
  pattern: (tuple_struct_pattern
    type: (scoped_identifier) @bind.init
    (mut_pattern (identifier) @bind.name))
  value: (_)? @bind.iter)

(let_declaration
  pattern: (tuple_struct_pattern
    type: (scoped_identifier) @bind.init
    (ref_pattern (identifier) @bind.name))
  value: (_)? @bind.iter)

(let_declaration
  pattern: (struct_pattern
    (field_pattern name: (shorthand_field_identifier) @bind.name @bind.init))
  value: (_)? @bind.iter)

(let_declaration
  pattern: (struct_pattern
    (field_pattern
      name: (field_identifier) @bind.init
      pattern: (identifier) @bind.name))
  value: (_)? @bind.iter)

(let_declaration
  pattern: (struct_pattern
    (field_pattern
      name: (field_identifier) @bind.init
      pattern: (mut_pattern (identifier) @bind.name)))
  value: (_)? @bind.iter)

(let_declaration
  pattern: (struct_pattern
    (field_pattern
      name: (field_identifier) @bind.init
      pattern: (ref_pattern (identifier) @bind.name)))
  value: (_)? @bind.iter)

; `match expr { Some(x) => ..., Ok(x) => ... }` unwraps container element type into each arm
((match_expression
  value: (_) @bind.iter
  body: (match_block
    (match_arm
      pattern: (match_pattern
        (tuple_struct_pattern
          type: (identifier) @_ctor
          (identifier) @bind.name)))))
 (#match? @_ctor "^(Some|Ok|Err)$"))

((match_expression
  value: (_) @bind.iter
  body: (match_block
    (match_arm
      pattern: (match_pattern
        (tuple_struct_pattern
          type: (identifier) @_ctor
          (mut_pattern (identifier) @bind.name))))))
 (#match? @_ctor "^(Some|Ok|Err)$"))

((match_expression
  value: (_) @bind.iter
  body: (match_block
    (match_arm
      pattern: (match_pattern
        (tuple_struct_pattern
          type: (identifier) @_ctor
          (ref_pattern (identifier) @bind.name))))))
 (#match? @_ctor "^(Some|Ok|Err)$"))

; Destructured enum-variant / tuple-struct / struct / reference / match-arm binders
(tuple_struct_pattern
  type: (scoped_identifier) @bind.init
  (identifier) @bind.name)

(tuple_struct_pattern
  type: (scoped_identifier) @bind.init
  (mut_pattern (identifier) @bind.name))

(tuple_struct_pattern
  type: (scoped_identifier) @bind.init
  (ref_pattern (identifier) @bind.name))

(tuple_struct_pattern
  type: (scoped_identifier) @bind.init
  (ref_pattern (mut_pattern (identifier) @bind.name)))

(struct_pattern
  (field_pattern
    name: (shorthand_field_identifier) @bind.name @bind.init))

(struct_pattern
  (field_pattern
    name: (field_identifier) @bind.init
    pattern: (identifier) @bind.name))

(struct_pattern
  (field_pattern
    name: (field_identifier) @bind.init
    pattern: (mut_pattern (identifier) @bind.name)))

(struct_pattern
  (field_pattern
    name: (field_identifier) @bind.init
    pattern: (ref_pattern (identifier) @bind.name)))

(reference_pattern
  (identifier) @bind.name)

(reference_pattern
  (mut_pattern (identifier) @bind.name))

(ref_pattern
  (identifier) @bind.name)

(ref_pattern
  (mut_pattern (identifier) @bind.name))

(tuple_pattern
  (identifier) @bind.name)

(tuple_struct_pattern
  (identifier) @bind.name)

(tuple_struct_pattern
  (mut_pattern (identifier) @bind.name))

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
