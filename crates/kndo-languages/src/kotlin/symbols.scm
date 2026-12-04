; Classes, interfaces, data/enum/sealed classes, objects
((class_declaration
  name: (identifier) @symbol.name) @symbol.node
 (#set! kind "type"))

((object_declaration
  name: (identifier) @symbol.name) @symbol.node
 (#set! kind "type"))

; Functions & methods (owner nesting determines method vs top-level function)
((function_declaration
  name: (identifier) @symbol.name
  (type)? @symbol.return_type) @symbol.node
 (#set! kind "function"))

; Top-level and class-body properties (`val`/`var`)
((source_file
  (property_declaration
    (variable_declaration
      (identifier) @symbol.name
      (type)? @symbol.type)
    (expression)? @symbol.init) @symbol.node)
 (#set! kind "field"))

((class_body
  (property_declaration
    (variable_declaration
      (identifier) @symbol.name
      (type)? @symbol.type)
    (expression)? @symbol.init) @symbol.node)
 (#set! kind "field"))

; Primary constructor `val`/`var` properties
((class_parameter
  (identifier) @symbol.name
  (type)? @symbol.type) @symbol.node
 (#set! kind "field"))

; Enum entries
((enum_entry
  (identifier) @symbol.name) @symbol.node
 (#set! kind "enum-variant"))

; Inheritance & interface delegation
((delegation_specifier
  (type) @relation.target) @relation.node
 (#set! relation "extends"))

((delegation_specifier
  (constructor_invocation
    (type) @relation.target)) @relation.node
 (#set! relation "extends"))

; Function parameters
(function_declaration
  (function_value_parameters
    (parameter
      (identifier) @symbol.param.name
      (type)? @symbol.param.type))) @symbol.node

; Generic type parameters
(class_declaration
  (type_parameters
    (type_parameter (identifier) @symbol.type_param))) @symbol.node

(function_declaration
  (type_parameters
    (type_parameter (identifier) @symbol.type_param))) @symbol.node

; Annotations as markers
(function_declaration
  (modifiers (annotation) @symbol.marker)) @symbol.node

(class_declaration
  (modifiers (annotation) @symbol.marker)) @symbol.node
