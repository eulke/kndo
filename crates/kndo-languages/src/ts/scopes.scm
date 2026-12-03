; Lexical scopes in TypeScript / TSX / JavaScript
(function_declaration) @scope
(function_expression) @scope
(arrow_function) @scope
(method_definition) @scope
(statement_block) @scope
(for_statement) @scope
(for_in_statement) @scope
(catch_clause) @scope
(switch_case) @scope
(switch_default) @scope

; Function / method parameters (typed & untyped)
(function_expression
  name: (identifier) @bind.name)

(generator_function
  name: (identifier) @bind.name)

(required_parameter
  pattern: (identifier) @bind.name
  type: (type_annotation (_) @bind.type)?)

(optional_parameter
  pattern: (identifier) @bind.name
  type: (type_annotation (_) @bind.type)?)

(arrow_function
  parameter: (identifier) @bind.name)

; Variable declarators (locals; top-level symbols are automatically skipped as binders)
(variable_declarator
  name: (identifier) @bind.name
  type: (type_annotation (_) @bind.type)?
  value: (_)? @bind.init)

; Destructured shorthand local variables: `const { a, b = 1 } = obj`
(object_pattern
  (shorthand_property_identifier_pattern) @bind.name)

(object_pattern
  (object_assignment_pattern
    left: (shorthand_property_identifier_pattern) @bind.name))

(object_pattern
  (pair_pattern
    value: (identifier) @bind.name))

(array_pattern
  (identifier) @bind.name)

; Rest & default-valued pattern binders: `const [a, ...args] = xs`, `function f(x = 1)`
(rest_pattern
  (identifier) @bind.name)

(assignment_pattern
  left: (identifier) @bind.name)

; For-of / for-in loop variable: `for (const item of items)`
(for_in_statement
  left: (identifier) @bind.name
  right: (_) @bind.iter)

; Catch clause error variable
(catch_clause
  parameter: (identifier) @bind.name)

; Type declaration scopes for type parameters, `infer`, and mapped types
(class_declaration) @scope
(abstract_class_declaration) @scope
(interface_declaration) @scope
(type_alias_declaration) @scope
(function_signature) @scope
(method_signature) @scope
(abstract_method_signature) @scope
(conditional_type) @scope
(index_signature) @scope

; Generic type parameters (with optional `extends` constraint)
(type_parameter
  name: (type_identifier) @bind.name
  constraint: (constraint (_) @bind.type)?)

; Conditional type `infer R` and mapped type `[K in Key]` bindings
(infer_type
  (type_identifier) @bind.name)

(mapped_type_clause
  name: (type_identifier) @bind.name)
