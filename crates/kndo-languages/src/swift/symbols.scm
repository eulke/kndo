; Protocols (interfaces)
((protocol_declaration
  name: (type_identifier) @symbol.name) @symbol.node
  (#set! kind "interface"))

((protocol_declaration
  (inheritance_specifier inherits_from: (_) @relation.target)) @relation.node
  (#set! relation "extends"))

; Classes, structs, enums, actors (excluding `extension` which adds members out-of-body!)
((class_declaration
  declaration_kind: "class"
  name: (type_identifier) @symbol.name) @symbol.node
  (#set! kind "type"))

((class_declaration
  declaration_kind: "struct"
  name: (type_identifier) @symbol.name) @symbol.node
  (#set! kind "type"))

((class_declaration
  declaration_kind: "enum"
  name: (type_identifier) @symbol.name) @symbol.node
  (#set! kind "type"))

((class_declaration
  declaration_kind: "actor"
  name: (type_identifier) @symbol.name) @symbol.node
  (#set! kind "type"))

; Type inheritance / protocol conformances on nominal types and extensions
((class_declaration
  declaration_kind: "class"
  (inheritance_specifier inherits_from: (_) @relation.target)) @relation.node
  (#set! relation "extends"))

((class_declaration
  declaration_kind: "struct"
  (inheritance_specifier inherits_from: (_) @relation.target)) @relation.node
  (#set! relation "implements"))

((class_declaration
  declaration_kind: "enum"
  (inheritance_specifier inherits_from: (_) @relation.target)) @relation.node
  (#set! relation "implements"))

((class_declaration
  declaration_kind: "actor"
  (inheritance_specifier inherits_from: (_) @relation.target)) @relation.node
  (#set! relation "implements"))

((class_declaration
  declaration_kind: "extension"
  (inheritance_specifier inherits_from: (_) @relation.target)) @relation.node
  (#set! relation "implements"))

; Out-of-body extension nested types (`extension Outer { struct Inner {} }`)
((class_declaration
  declaration_kind: "extension"
  name: (_) @symbol.owner_type
  body: (class_body
    (class_declaration
      declaration_kind: "class"
      name: (type_identifier) @symbol.name) @symbol.node))
  (#set! kind "type"))

((class_declaration
  declaration_kind: "extension"
  name: (_) @symbol.owner_type
  body: (class_body
    (class_declaration
      declaration_kind: "struct"
      name: (type_identifier) @symbol.name) @symbol.node))
  (#set! kind "type"))

((class_declaration
  declaration_kind: "extension"
  name: (_) @symbol.owner_type
  body: (class_body
    (class_declaration
      declaration_kind: "enum"
      name: (type_identifier) @symbol.name) @symbol.node))
  (#set! kind "type"))

((class_declaration
  declaration_kind: "extension"
  name: (_) @symbol.owner_type
  body: (class_body
    (class_declaration
      declaration_kind: "actor"
      name: (type_identifier) @symbol.name) @symbol.node))
  (#set! kind "type"))

((class_declaration
  declaration_kind: "extension"
  name: (_) @symbol.owner_type
  body: (class_body
    (typealias_declaration
      name: (type_identifier) @symbol.name
      value: (_) @symbol.type) @symbol.node))
  (#set! kind "type"))

; Out-of-body extension members (`extension Session { func request(...) }`)
((class_declaration
  declaration_kind: "extension"
  name: (_) @symbol.owner_type
  body: (class_body
    (function_declaration
      name: (simple_identifier) @symbol.name
      return_type: (_)? @symbol.return_type) @symbol.node))
  (#set! kind "method"))

((class_declaration
  declaration_kind: "extension"
  name: (_) @symbol.owner_type
  body: (class_body
    (property_declaration
      name: (pattern bound_identifier: (simple_identifier) @symbol.name)
      (type_annotation)? @symbol.type
      value: (_)? @symbol.init) @symbol.node))
  (#set! kind "field"))

((class_declaration
  declaration_kind: "extension"
  name: (_) @symbol.owner_type
  body: (class_body
    (init_declaration
      name: "init" @symbol.name) @symbol.node))
  (#set! kind "constructor"))

; In-body methods, constructors, properties, and enum cases
((class_body
  (function_declaration
    name: (simple_identifier) @symbol.name
    return_type: (_)? @symbol.return_type) @symbol.node)
  (#set! kind "method"))

((enum_class_body
  (function_declaration
    name: (simple_identifier) @symbol.name
    return_type: (_)? @symbol.return_type) @symbol.node)
  (#set! kind "method"))

((protocol_body
  (protocol_function_declaration
    name: (simple_identifier) @symbol.name
    return_type: (_)? @symbol.return_type) @symbol.node)
  (#set! kind "method"))

((class_body
  (init_declaration
    name: "init" @symbol.name) @symbol.node)
  (#set! kind "constructor"))

((enum_class_body
  (init_declaration
    name: "init" @symbol.name) @symbol.node)
  (#set! kind "constructor"))

((protocol_body
  (init_declaration
    name: "init" @symbol.name) @symbol.node)
  (#set! kind "constructor"))

((class_body
  (property_declaration
    name: (pattern bound_identifier: (simple_identifier) @symbol.name)
    (type_annotation)? @symbol.type
    value: (_)? @symbol.init) @symbol.node)
  (#set! kind "field"))

((enum_class_body
  (property_declaration
    name: (pattern bound_identifier: (simple_identifier) @symbol.name)
    (type_annotation)? @symbol.type
    value: (_)? @symbol.init) @symbol.node)
  (#set! kind "field"))

((protocol_body
  (protocol_property_declaration
    name: (pattern bound_identifier: (simple_identifier) @symbol.name)
    (type_annotation)? @symbol.type) @symbol.node)
  (#set! kind "field"))

((enum_entry
  name: (simple_identifier) @symbol.name) @symbol.node
  (#set! kind "enum-variant"))

; Typealiases (tree-sitter-swift emits RHS under `name:`, so match positional tokens around `=`)
((typealias_declaration
  "typealias"
  (type_identifier) @symbol.name
  "="
  (_) @symbol.type) @symbol.node
  (#set! kind "type"))

; Top-level functions and properties (extension & in-body patterns above win dedup by name_span)
((source_file
  (function_declaration
    name: (simple_identifier) @symbol.name
    return_type: (_)? @symbol.return_type) @symbol.node)
  (#set! kind "function"))

((source_file
  (property_declaration
    name: (pattern bound_identifier: (simple_identifier) @symbol.name)
    (type_annotation)? @symbol.type
    value: (_)? @symbol.init) @symbol.node)
  (#set! kind "variable"))

; Parameters & return types attached to functions, protocol methods & initializers
(function_declaration
  (parameter
    name: (simple_identifier) @symbol.param.name
    ":"
    (_) @symbol.param.type)) @symbol.node

(init_declaration
  (parameter
    name: (simple_identifier) @symbol.param.name
    ":"
    (_) @symbol.param.type)) @symbol.node

(function_declaration
  "->"
  (_) @symbol.return_type) @symbol.node

(protocol_function_declaration
  "->"
  (_) @symbol.return_type) @symbol.node

; Generic type parameters
(class_declaration
  (type_parameters (type_parameter (type_identifier) @symbol.type_param))) @symbol.node

(protocol_declaration
  (type_parameters (type_parameter (type_identifier) @symbol.type_param))) @symbol.node

(function_declaration
  (type_parameters (type_parameter (type_identifier) @symbol.type_param))) @symbol.node

(init_declaration
  (type_parameters (type_parameter (type_identifier) @symbol.type_param))) @symbol.node

(typealias_declaration
  (type_parameters (type_parameter (type_identifier) @symbol.type_param))) @symbol.node

; Attributes (`@MainActor`, `@objc`, `@IBAction`, `@Test`, etc.)
(class_declaration (modifiers (attribute) @symbol.marker)) @symbol.node
(protocol_declaration (modifiers (attribute) @symbol.marker)) @symbol.node
(function_declaration (modifiers (attribute) @symbol.marker)) @symbol.node
(property_declaration (modifiers (attribute) @symbol.marker)) @symbol.node
