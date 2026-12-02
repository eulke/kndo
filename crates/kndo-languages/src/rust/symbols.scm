; Methods inside `impl Type { fn foo() ... }` (inherent & trait impls)
((impl_item
  type: (_) @symbol.owner_type
  body: (declaration_list
    (function_item
      name: (identifier) @symbol.name
      return_type: (_)? @symbol.return_type) @symbol.node))
 (#set! kind "method"))

; Trait method signatures & default methods
((trait_item
  body: (declaration_list
    (function_signature_item
      name: (identifier) @symbol.name
      return_type: (_)? @symbol.return_type) @symbol.node))
 (#set! kind "method"))

((trait_item
  body: (declaration_list
    (function_item
      name: (identifier) @symbol.name
      return_type: (_)? @symbol.return_type) @symbol.node))
 (#set! kind "method"))

; Free functions (deduplication by name_span ensures impl/trait methods above win)
((function_item
  name: (identifier) @symbol.name
  return_type: (_)? @symbol.return_type) @symbol.node
 (#set! kind "function"))

; Structs, enums, unions, type aliases
((struct_item
  name: (type_identifier) @symbol.name) @symbol.node
 (#set! kind "type"))

((enum_item
  name: (type_identifier) @symbol.name) @symbol.node
 (#set! kind "type"))

((union_item
  name: (type_identifier) @symbol.name) @symbol.node
 (#set! kind "type"))

((type_item
  name: (type_identifier) @symbol.name
  type: (_) @symbol.type) @symbol.node
 (#set! kind "type"))

; Traits & trait associated types
((trait_item
  name: (type_identifier) @symbol.name) @symbol.node
 (#set! kind "interface"))

((trait_item
  body: (declaration_list
    (associated_type
      name: (type_identifier) @symbol.name) @symbol.node))
 (#set! kind "type"))

; Declarative macros (`macro_rules! foo { ... }`)
((macro_definition
  name: (identifier) @symbol.name) @symbol.node
 (#set! kind "function"))

; Struct & union fields (enum struct-variant payload fields belong to the variant itself)
((struct_item
  body: (field_declaration_list
    (field_declaration
      name: (field_identifier) @symbol.name
      type: (_) @symbol.type) @symbol.node))
 (#set! kind "field"))

((union_item
  body: (field_declaration_list
    (field_declaration
      name: (field_identifier) @symbol.name
      type: (_) @symbol.type) @symbol.node))
 (#set! kind "field"))

; Enum variants
((enum_variant
  name: (identifier) @symbol.name) @symbol.node
 (#set! kind "enum-variant"))

; Associated constants inside `impl Type { const X: T = ...; }`
((impl_item
  type: (_) @symbol.owner_type
  body: (declaration_list
    (const_item
      name: (identifier) @symbol.name
      type: (_) @symbol.type) @symbol.node))
 (#set! kind "constant"))

; Constants & statics
((const_item
  name: (identifier) @symbol.name
  type: (_) @symbol.type) @symbol.node
 (#set! kind "constant"))

((static_item
  name: (identifier) @symbol.name
  type: (_) @symbol.type) @symbol.node
 (#set! kind "variable"))

; Inline modules `mod foo { ... }`
((mod_item
  name: (identifier) @symbol.name
  body: (declaration_list)) @symbol.node
 (#set! kind "module"))

; Function parameters (attached to symbol node)
(function_item
  parameters: (parameters
    (parameter
      pattern: (identifier) @symbol.param.name
      type: (_) @symbol.param.type))) @symbol.node

; Generic type parameters
(function_item
  type_parameters: (type_parameters
    (type_parameter name: (type_identifier) @symbol.type_param))) @symbol.node

(struct_item
  type_parameters: (type_parameters
    (type_parameter name: (type_identifier) @symbol.type_param))) @symbol.node

(enum_item
  type_parameters: (type_parameters
    (type_parameter name: (type_identifier) @symbol.type_param))) @symbol.node

(trait_item
  type_parameters: (type_parameters
    (type_parameter name: (type_identifier) @symbol.type_param))) @symbol.node
