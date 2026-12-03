; Lexical scopes
(function_declaration) @scope
(init_declaration) @scope
(deinit_declaration) @scope
(subscript_declaration) @scope
(class_declaration) @scope
(protocol_declaration) @scope
(typealias_declaration) @scope
(lambda_literal) @scope
(statements) @scope
(for_statement) @scope
(if_statement) @scope
(guard_statement) @scope
(while_statement) @scope
(switch_entry) @scope
(catch_block) @scope
(do_statement) @scope
(computed_setter) @scope
(willset_clause) @scope
(didset_clause) @scope

; Function, initializer & subscript parameters (omit field name on type because tree-sitter-swift aliases `_type` field ids)
(parameter
  name: (simple_identifier) @bind.name
  ":"
  (_) @bind.type)

(parameter
  name: (simple_identifier) @bind.name)

; Generic type parameters and `where` conformance constraints
(type_parameter
  (type_identifier) @bind.name
  .
  (_) @bind.type)

(type_parameter
  (type_identifier) @bind.name)

(inheritance_constraint
  constrained_type: (user_type (type_identifier) @bind.name)
  inherits_from: (_) @bind.type)

; Closure / lambda parameters & capture lists
(lambda_parameter
  name: (simple_identifier) @bind.name
  ":"
  (_) @bind.type)

(lambda_parameter
  name: (simple_identifier) @bind.name)

(capture_list_item
  name: (simple_identifier) @bind.name
  value: (_)? @bind.init)

; Property accessor explicit parameter names (`set(v)`, `willSet(newVal)`, `didSet(oldVal)`)
(computed_setter
  (simple_identifier) @bind.name)
(willset_clause
  (simple_identifier) @bind.name)
(didset_clause
  (simple_identifier) @bind.name)

; Local `let`/`var` declarations (top-level / type-level Symbol declarations are auto-excluded)
(property_declaration
  name: (pattern bound_identifier: (simple_identifier) @bind.name)
  (type_annotation)? @bind.type
  value: (_)? @bind.init)

; `for item in collection`
(for_statement
  item: (pattern bound_identifier: (simple_identifier) @bind.name)
  collection: (_) @bind.iter)

; Destructured tuple / `case let` / nested pattern bindings
(pattern
  bound_identifier: (simple_identifier) @bind.name)

; Optional bindings (`if let x = expr`, `guard let x = expr`, `while let x = expr`)
(if_statement
  bound_identifier: (simple_identifier) @bind.name)
(guard_statement
  bound_identifier: (simple_identifier) @bind.name)
(while_statement
  bound_identifier: (simple_identifier) @bind.name)

; Catch block error binding
(catch_block
  error: (pattern bound_identifier: (simple_identifier) @bind.name))
