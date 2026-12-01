; Lexical scopes in Go
(function_declaration) @scope
(method_declaration) @scope
(func_literal) @scope
(block) @scope
(if_statement) @scope
(for_statement) @scope
(expression_switch_statement) @scope
(type_switch_statement) @scope
(select_statement) @scope
(expression_case) @scope
(default_case) @scope
(type_case) @scope
(communication_case) @scope

; Function/method parameters & receivers & named return values
(parameter_declaration
  name: (identifier) @bind.name
  type: (_) @bind.type)

(variadic_parameter_declaration
  name: (identifier) @bind.name
  type: (_) @bind.type)

; Short variable declarations: `x := expr` and first variable of `x, err := call()`
(short_var_declaration
  left: (expression_list . (identifier) @bind.name)
  right: (expression_list . (_) @bind.init .))

; Remaining variables of multi-variable short declarations: `x, err := call()`
(short_var_declaration
  left: (expression_list (identifier) @bind.name))

; Local var / const declarations inside blocks (top-level ones are skipped automatically)
(var_spec
  name: (identifier) @bind.name
  type: (_) @bind.type)

(var_spec
  name: (identifier) @bind.name
  !type
  value: (expression_list . (_) @bind.init .))

(var_spec
  name: (identifier) @bind.name)

(const_spec
  name: (identifier) @bind.name)

; Range loop binders
(range_clause
  left: (expression_list (identifier) @bind.name))

; Type switch alias: `switch v := x.(type)`
(type_switch_statement
  alias: (expression_list (identifier) @bind.name))

; Generic type parameters
(type_parameter_declaration
  name: (identifier) @bind.name)
