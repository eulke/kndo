; Functions
((function_declaration
  name: (identifier) @symbol.name
  return_type: (type_annotation (_) @symbol.return_type)?) @symbol.node
 (#set! kind "function"))

((generator_function_declaration
  name: (identifier) @symbol.name
  return_type: (type_annotation (_) @symbol.return_type)?) @symbol.node
 (#set! kind "function"))

; Classes
((class_declaration
  name: (type_identifier) @symbol.name) @symbol.node
 (#set! kind "type"))

((abstract_class_declaration
  name: (type_identifier) @symbol.name) @symbol.node
 (#set! kind "type"))

; Interfaces
((interface_declaration
  name: (type_identifier) @symbol.name) @symbol.node
 (#set! kind "interface"))

; Type aliases
((type_alias_declaration
  name: (type_identifier) @symbol.name
  value: (_) @symbol.type) @symbol.node
 (#set! kind "type"))

; Enums
((enum_declaration
  name: (identifier) @symbol.name) @symbol.node
 (#set! kind "type"))

; Class methods & interface method signatures
((method_definition
  name: (property_identifier) @symbol.name
  return_type: (type_annotation (_) @symbol.return_type)?) @symbol.node
 (#set! kind "method"))

((method_signature
  name: (property_identifier) @symbol.name
  return_type: (type_annotation (_) @symbol.return_type)?) @symbol.node
 (#set! kind "method"))

((abstract_method_signature
  name: (property_identifier) @symbol.name
  return_type: (type_annotation (_) @symbol.return_type)?) @symbol.node
 (#set! kind "method"))

; Class fields & interface properties
((public_field_definition
  name: (property_identifier) @symbol.name
  type: (type_annotation (_) @symbol.type)?
  value: (_)? @symbol.init) @symbol.node
 (#set! kind "field"))

((property_signature
  name: (property_identifier) @symbol.name
  type: (type_annotation (_) @symbol.type)?) @symbol.node
 (#set! kind "field"))

; Top-level const / let / var (program or direct export_statement)
((program
  (lexical_declaration
    (variable_declarator
      name: (identifier) @symbol.name
      type: (type_annotation (_) @symbol.type)?
      value: (_)? @symbol.init) @symbol.node))
 (#set! kind "constant"))

((program
  (export_statement
    declaration: (lexical_declaration
      (variable_declarator
        name: (identifier) @symbol.name
        type: (type_annotation (_) @symbol.type)?
        value: (_)? @symbol.init) @symbol.node)))
 (#set! kind "constant"))

((program
  (variable_declaration
    (variable_declarator
      name: (identifier) @symbol.name
      type: (type_annotation (_) @symbol.type)?
      value: (_)? @symbol.init) @symbol.node))
 (#set! kind "variable"))

((program
  (export_statement
    declaration: (variable_declaration
      (variable_declarator
        name: (identifier) @symbol.name
        type: (type_annotation (_) @symbol.type)?
        value: (_)? @symbol.init) @symbol.node)))
 (#set! kind "variable"))

; Heritage relations
((extends_clause
  value: (_) @relation.target) @relation.node
 (#set! relation "extends"))

((implements_clause
  (_) @relation.target) @relation.node
 (#set! relation "implements"))

((extends_type_clause
  type: (_) @relation.target) @relation.node
 (#set! relation "extends"))

; Decorators as markers
(class_declaration
  (decorator (_) @symbol.marker)) @symbol.node

; Generic type parameters
(function_declaration
  type_parameters: (type_parameters
    (type_parameter name: (type_identifier) @symbol.type_param))) @symbol.node

(generator_function_declaration
  type_parameters: (type_parameters
    (type_parameter name: (type_identifier) @symbol.type_param))) @symbol.node

(class_declaration
  type_parameters: (type_parameters
    (type_parameter name: (type_identifier) @symbol.type_param))) @symbol.node

(abstract_class_declaration
  type_parameters: (type_parameters
    (type_parameter name: (type_identifier) @symbol.type_param))) @symbol.node

(interface_declaration
  type_parameters: (type_parameters
    (type_parameter name: (type_identifier) @symbol.type_param))) @symbol.node

(type_alias_declaration
  type_parameters: (type_parameters
    (type_parameter name: (type_identifier) @symbol.type_param))) @symbol.node

(method_definition
  type_parameters: (type_parameters
    (type_parameter name: (type_identifier) @symbol.type_param))) @symbol.node

(method_signature
  type_parameters: (type_parameters
    (type_parameter name: (type_identifier) @symbol.type_param))) @symbol.node

; Type predicate return annotations (`x is Foo`)
(function_declaration
  return_type: (type_predicate_annotation
    (type_predicate type: (_) @symbol.return_type))) @symbol.node

(generator_function_declaration
  return_type: (type_predicate_annotation
    (type_predicate type: (_) @symbol.return_type))) @symbol.node

(method_definition
  return_type: (type_predicate_annotation
    (type_predicate type: (_) @symbol.return_type))) @symbol.node

(method_signature
  return_type: (type_predicate_annotation
    (type_predicate type: (_) @symbol.return_type))) @symbol.node

(abstract_method_signature
  return_type: (type_predicate_annotation
    (type_predicate type: (_) @symbol.return_type))) @symbol.node

; Function & method parameters (including destructured / default / rest patterns)
(function_declaration
  parameters: (formal_parameters
    (required_parameter
      pattern: (_)? @symbol.param.name
      type: (type_annotation (_) @symbol.param.type)?))) @symbol.node

(function_declaration
  parameters: (formal_parameters
    (optional_parameter
      pattern: (_)? @symbol.param.name
      type: (type_annotation (_) @symbol.param.type)?))) @symbol.node

(generator_function_declaration
  parameters: (formal_parameters
    (required_parameter
      pattern: (_)? @symbol.param.name
      type: (type_annotation (_) @symbol.param.type)?))) @symbol.node

(generator_function_declaration
  parameters: (formal_parameters
    (optional_parameter
      pattern: (_)? @symbol.param.name
      type: (type_annotation (_) @symbol.param.type)?))) @symbol.node

(method_definition
  parameters: (formal_parameters
    (required_parameter
      pattern: (_)? @symbol.param.name
      type: (type_annotation (_) @symbol.param.type)?))) @symbol.node

(method_definition
  parameters: (formal_parameters
    (optional_parameter
      pattern: (_)? @symbol.param.name
      type: (type_annotation (_) @symbol.param.type)?))) @symbol.node

(method_signature
  parameters: (formal_parameters
    (required_parameter
      pattern: (_)? @symbol.param.name
      type: (type_annotation (_) @symbol.param.type)?))) @symbol.node

(method_signature
  parameters: (formal_parameters
    (optional_parameter
      pattern: (_)? @symbol.param.name
      type: (type_annotation (_) @symbol.param.type)?))) @symbol.node

(abstract_method_signature
  parameters: (formal_parameters
    (required_parameter
      pattern: (_)? @symbol.param.name
      type: (type_annotation (_) @symbol.param.type)?))) @symbol.node

(abstract_method_signature
  parameters: (formal_parameters
    (optional_parameter
      pattern: (_)? @symbol.param.name
      type: (type_annotation (_) @symbol.param.type)?))) @symbol.node

; Arrow functions, function expressions, and generator expressions on `variable_declarator`
(variable_declarator
  value: [
    (arrow_function
      return_type: (type_annotation (_) @symbol.return_type))
    (function_expression
      return_type: (type_annotation (_) @symbol.return_type))
    (generator_function
      return_type: (type_annotation (_) @symbol.return_type))
  ]) @symbol.node

(variable_declarator
  value: [
    (arrow_function
      return_type: (type_predicate_annotation
        (type_predicate type: (_) @symbol.return_type)))
    (function_expression
      return_type: (type_predicate_annotation
        (type_predicate type: (_) @symbol.return_type)))
    (generator_function
      return_type: (type_predicate_annotation
        (type_predicate type: (_) @symbol.return_type)))
  ]) @symbol.node

(variable_declarator
  value: [
    (arrow_function
      type_parameters: (type_parameters
        (type_parameter name: (type_identifier) @symbol.type_param)))
    (function_expression
      type_parameters: (type_parameters
        (type_parameter name: (type_identifier) @symbol.type_param)))
    (generator_function
      type_parameters: (type_parameters
        (type_parameter name: (type_identifier) @symbol.type_param)))
  ]) @symbol.node

(variable_declarator
  value: [
    (arrow_function
      parameters: (formal_parameters
        (required_parameter
          pattern: (_)? @symbol.param.name
          type: (type_annotation (_) @symbol.param.type)?)))
    (function_expression
      parameters: (formal_parameters
        (required_parameter
          pattern: (_)? @symbol.param.name
          type: (type_annotation (_) @symbol.param.type)?)))
    (generator_function
      parameters: (formal_parameters
        (required_parameter
          pattern: (_)? @symbol.param.name
          type: (type_annotation (_) @symbol.param.type)?)))
  ]) @symbol.node

(variable_declarator
  value: [
    (arrow_function
      parameters: (formal_parameters
        (optional_parameter
          pattern: (_)? @symbol.param.name
          type: (type_annotation (_) @symbol.param.type)?)))
    (function_expression
      parameters: (formal_parameters
        (optional_parameter
          pattern: (_)? @symbol.param.name
          type: (type_annotation (_) @symbol.param.type)?)))
    (generator_function
      parameters: (formal_parameters
        (optional_parameter
          pattern: (_)? @symbol.param.name
          type: (type_annotation (_) @symbol.param.type)?)))
  ]) @symbol.node

(variable_declarator
  value: (arrow_function
    parameter: (identifier) @symbol.param.name)) @symbol.node

; Arrow functions, function expressions, and generator expressions on `public_field_definition`
(public_field_definition
  value: [
    (arrow_function
      return_type: (type_annotation (_) @symbol.return_type))
    (function_expression
      return_type: (type_annotation (_) @symbol.return_type))
    (generator_function
      return_type: (type_annotation (_) @symbol.return_type))
  ]) @symbol.node

(public_field_definition
  value: [
    (arrow_function
      return_type: (type_predicate_annotation
        (type_predicate type: (_) @symbol.return_type)))
    (function_expression
      return_type: (type_predicate_annotation
        (type_predicate type: (_) @symbol.return_type)))
    (generator_function
      return_type: (type_predicate_annotation
        (type_predicate type: (_) @symbol.return_type)))
  ]) @symbol.node

(public_field_definition
  value: [
    (arrow_function
      type_parameters: (type_parameters
        (type_parameter name: (type_identifier) @symbol.type_param)))
    (function_expression
      type_parameters: (type_parameters
        (type_parameter name: (type_identifier) @symbol.type_param)))
    (generator_function
      type_parameters: (type_parameters
        (type_parameter name: (type_identifier) @symbol.type_param)))
  ]) @symbol.node

(public_field_definition
  value: [
    (arrow_function
      parameters: (formal_parameters
        (required_parameter
          pattern: (_)? @symbol.param.name
          type: (type_annotation (_) @symbol.param.type)?)))
    (function_expression
      parameters: (formal_parameters
        (required_parameter
          pattern: (_)? @symbol.param.name
          type: (type_annotation (_) @symbol.param.type)?)))
    (generator_function
      parameters: (formal_parameters
        (required_parameter
          pattern: (_)? @symbol.param.name
          type: (type_annotation (_) @symbol.param.type)?)))
  ]) @symbol.node

(public_field_definition
  value: [
    (arrow_function
      parameters: (formal_parameters
        (optional_parameter
          pattern: (_)? @symbol.param.name
          type: (type_annotation (_) @symbol.param.type)?)))
    (function_expression
      parameters: (formal_parameters
        (optional_parameter
          pattern: (_)? @symbol.param.name
          type: (type_annotation (_) @symbol.param.type)?)))
    (generator_function
      parameters: (formal_parameters
        (optional_parameter
          pattern: (_)? @symbol.param.name
          type: (type_annotation (_) @symbol.param.type)?)))
  ]) @symbol.node

(public_field_definition
  value: (arrow_function
    parameter: (identifier) @symbol.param.name)) @symbol.node
