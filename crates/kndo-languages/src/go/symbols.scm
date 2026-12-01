; Top-level functions
((function_declaration
  name: (identifier) @symbol.name
  result: (_)? @symbol.return_type) @symbol.node
 (#set! kind "function"))

; Methods with receiver type (may live in a different file from their owner struct)
((method_declaration
  receiver: (parameter_list
    (parameter_declaration
      type: (_) @symbol.owner_type))
  name: (field_identifier) @symbol.name
  result: (_)? @symbol.return_type) @symbol.node
 (#set! kind "method"))

; Interface types
((type_spec
  name: (type_identifier) @symbol.name
  type: (interface_type)) @symbol.node
 (#set! kind "interface"))

; Non-interface type declarations (structs, named types, etc.)
((type_spec
  name: (type_identifier) @symbol.name
  type: (_) @symbol.type) @symbol.node
 (#set! kind "type"))

; Type aliases
((type_alias
  name: (type_identifier) @symbol.name
  type: (_) @symbol.type) @symbol.node
 (#set! kind "type"))

; Named struct fields
((field_declaration
  name: (field_identifier) @symbol.name
  type: (_) @symbol.type) @symbol.node
 (#set! kind "field"))

; Embedded struct types (unnamed field_declaration)
((field_declaration
  !name
  type: (_) @relation.target) @relation.node
 (#set! relation "embeds"))

; Embedded interface types inside `interface { http.ResponseWriter }`
((interface_type
  (type_elem (_) @relation.target)) @relation.node
 (#set! relation "embeds"))

; Interface method signatures
((method_elem
  name: (field_identifier) @symbol.name
  result: (_)? @symbol.return_type) @symbol.node
 (#set! kind "method"))

; Package-level vars & consts
((source_file
  (var_declaration
    (var_spec
      name: (identifier) @symbol.name
      type: (_)? @symbol.type
      value: (expression_list (_) @symbol.init)?) @symbol.node))
 (#set! kind "variable"))

((source_file
  (var_declaration
    (var_spec_list
      (var_spec
        name: (identifier) @symbol.name
        type: (_)? @symbol.type
        value: (expression_list (_) @symbol.init)?) @symbol.node)))
 (#set! kind "variable"))

((source_file
  (const_declaration
    (const_spec
      name: (identifier) @symbol.name
      type: (_)? @symbol.type) @symbol.node))
 (#set! kind "constant"))

; Generic type parameters on functions & types
(function_declaration
  type_parameters: (type_parameter_list
    (type_parameter_declaration
      name: (identifier) @symbol.type_param))) @symbol.node

(type_spec
  type_parameters: (type_parameter_list
    (type_parameter_declaration
      name: (identifier) @symbol.type_param))) @symbol.node
