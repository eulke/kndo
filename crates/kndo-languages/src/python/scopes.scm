; Lexical scopes (in Python, functions, lambdas, and hoisted comprehensions introduce scopes)
(function_definition) @scope
(lambda) @scope
(list_comprehension) @scope.hoisted
(dictionary_comprehension) @scope.hoisted
(set_comprehension) @scope.hoisted
(generator_expression) @scope.hoisted

; Function parameters (simple, typed, default, typed-default, *args, **kwargs)
(parameters (identifier) @bind.name)
(typed_parameter (identifier) @bind.name type: (_) @bind.type)
(typed_parameter (dictionary_splat_pattern (identifier) @bind.name) type: (_) @bind.type)
(typed_parameter (list_splat_pattern (identifier) @bind.name) type: (_) @bind.type)
(default_parameter name: (identifier) @bind.name value: (_) @bind.init)
(typed_default_parameter name: (identifier) @bind.name type: (_) @bind.type value: (_) @bind.init)
(list_splat_pattern (identifier) @bind.name)
(dictionary_splat_pattern (identifier) @bind.name)

; Lambda parameters
(lambda_parameters (identifier) @bind.name)

; Local variable assignments (`x = expr`, `x: Type = expr`, `x: Type`)
; Note: top-level / class-body Symbol declarations are automatically excluded by kndo-syntax.
(assignment
  left: (identifier) @bind.name
  type: (_)? @bind.type
  right: (_)? @bind.init)

; Unpacking assignments (`a, b = expr`, `(a, b) = expr`, `[a, b] = expr`, `i, (k, v) = expr`)
(assignment left: (pattern_list (identifier) @bind.name))
(assignment left: (pattern_list (tuple_pattern (identifier) @bind.name)))
(assignment left: (tuple_pattern (identifier) @bind.name))
(assignment left: (tuple_pattern (tuple_pattern (identifier) @bind.name)))
(assignment left: (list_pattern (identifier) @bind.name))

; Walrus operator (`(x := expr)`)
(named_expression
  name: (identifier) @bind.name
  value: (_) @bind.init)

; For loops & comprehensions (`for x in seq:`, `for a, b in seq:`, `for i, (k, v) in seq:`)
(for_statement left: (identifier) @bind.name right: (_) @bind.iter)
(for_statement left: (pattern_list (identifier) @bind.name))
(for_statement left: (pattern_list (tuple_pattern (identifier) @bind.name)))
(for_statement left: (tuple_pattern (identifier) @bind.name))
(for_statement left: (tuple_pattern (tuple_pattern (identifier) @bind.name)))
(for_in_clause left: (identifier) @bind.name right: (_) @bind.iter)
(for_in_clause left: (pattern_list (identifier) @bind.name))
(for_in_clause left: (pattern_list (tuple_pattern (identifier) @bind.name)))
(for_in_clause left: (tuple_pattern (identifier) @bind.name))
(for_in_clause left: (tuple_pattern (tuple_pattern (identifier) @bind.name)))

; `with expr as alias:` and `except Err as e:`
(as_pattern (_) @bind.init alias: (as_pattern_target (identifier) @bind.name))
