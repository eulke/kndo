; Lexical scopes in Kotlin
(function_declaration) @scope
(lambda_literal) @scope
(block) @scope
(for_statement) @scope
(catch_block) @scope
(when_entry) @scope

; Function parameters
(parameter
  (identifier) @bind.name
  (type)? @bind.type)

; Primary constructor parameters (when not `val`/`var` properties; symbol names are skipped automatically)
(class_parameter
  (identifier) @bind.name
  (type)? @bind.type)

; Local `val` / `var` property declarations inside functions/blocks
(property_declaration
  (variable_declaration
    (identifier) @bind.name
    (type)? @bind.type)
  (expression)? @bind.init)

; For-loop variables
(for_statement
  (variable_declaration
    (identifier) @bind.name
    (type)? @bind.type))

; Catch block exception parameter
(catch_block
  (identifier) @bind.name
  (type)? @bind.type)

; Lambda parameters
(lambda_parameters
  (variable_declaration
    (identifier) @bind.name
    (type)? @bind.type))

; Generic type parameters (with optional upper bound `<T : Table>`)
(type_parameter
  (identifier) @bind.name
  (type)? @bind.type)
