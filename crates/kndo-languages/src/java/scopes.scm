; Lexical scopes in Java
(method_declaration) @scope
(constructor_declaration) @scope
(lambda_expression) @scope
(block) @scope
(for_statement) @scope
(enhanced_for_statement) @scope
(try_statement) @scope
(try_with_resources_statement) @scope
(catch_clause) @scope
(switch_block_statement_group) @scope
(switch_rule) @scope

; Method & constructor parameters
(formal_parameter
  type: (_) @bind.type
  name: (identifier) @bind.name)

(spread_parameter
  (variable_declarator name: (identifier) @bind.name))

; Local variable declarations (typed, including `var x = expr`)
(local_variable_declaration
  type: (_) @bind.type
  declarator: (variable_declarator
    name: (identifier) @bind.name
    value: (_)? @bind.init))

; Enhanced for-loop variable: `for (User u : users)`
(enhanced_for_statement
  type: (_) @bind.type
  name: (identifier) @bind.name)

; Catch parameter
(catch_formal_parameter
  (catch_type (_) @bind.type)
  name: (identifier) @bind.name)

; Try-with-resources variable
(resource
  type: (_) @bind.type
  name: (identifier) @bind.name
  value: (_)? @bind.init)

; Lambda parameters
(inferred_parameters
  (identifier) @bind.name)

(lambda_expression
  parameters: (identifier) @bind.name)

; Generic type parameters (with optional `extends` bound, e.g. `<M extends Map>`)
(type_parameter
  (type_identifier) @bind.name
  (type_bound
    (_) @bind.type)?)
