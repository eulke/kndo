; Lexical scopes
(function_declaration) @scope
(init_declaration) @scope
(deinit_declaration) @scope
(lambda_literal) @scope
(statements) @scope
(for_statement) @scope
(if_statement) @scope
(guard_statement) @scope
(while_statement) @scope
(switch_entry) @scope
(catch_block) @scope
(do_statement) @scope

; Function & initializer parameters
(parameter
  name: (simple_identifier) @bind.name
  type: (_) @bind.type)

; Closure / lambda parameters
(lambda_parameter
  name: (simple_identifier) @bind.name
  type: (_)? @bind.type)

; Local `let`/`var` declarations (top-level / type-level Symbol declarations are auto-excluded)
(property_declaration
  name: (pattern bound_identifier: (simple_identifier) @bind.name)
  (type_annotation type: (_) @bind.type)?
  value: (_)? @bind.init)

; `for item in collection`
(for_statement
  item: (pattern bound_identifier: (simple_identifier) @bind.name)
  collection: (_) @bind.iter)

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
