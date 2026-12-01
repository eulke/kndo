; Classes, interfaces, enums, records, annotations
((class_declaration
  name: (identifier) @symbol.name) @symbol.node
 (#set! kind "type"))

((interface_declaration
  name: (identifier) @symbol.name) @symbol.node
 (#set! kind "interface"))

((enum_declaration
  name: (identifier) @symbol.name) @symbol.node
 (#set! kind "type"))

((record_declaration
  name: (identifier) @symbol.name) @symbol.node
 (#set! kind "type"))

((annotation_type_declaration
  name: (identifier) @symbol.name) @symbol.node
 (#set! kind "interface"))

; Methods & constructors
((method_declaration
  type: (_) @symbol.return_type
  name: (identifier) @symbol.name) @symbol.node
 (#set! kind "method"))

((constructor_declaration
  name: (identifier) @symbol.name) @symbol.node
 (#set! kind "constructor"))

; Fields & enum constants
((field_declaration
  type: (_) @symbol.type
  declarator: (variable_declarator
    name: (identifier) @symbol.name
    value: (_)? @symbol.init)) @symbol.node
 (#set! kind "field"))

((enum_constant
  name: (identifier) @symbol.name) @symbol.node
 (#set! kind "enum-variant"))

; Inheritance & interface implementation relations
((class_declaration
  superclass: (superclass (_) @relation.target)) @relation.node
 (#set! relation "extends"))

((class_declaration
  interfaces: (super_interfaces (type_list (_) @relation.target))) @relation.node
 (#set! relation "implements"))

((enum_declaration
  interfaces: (super_interfaces (type_list (_) @relation.target))) @relation.node
 (#set! relation "implements"))

((record_declaration
  interfaces: (super_interfaces (type_list (_) @relation.target))) @relation.node
 (#set! relation "implements"))

((interface_declaration
  (extends_interfaces (type_list (_) @relation.target))) @relation.node
 (#set! relation "extends"))

; Method parameters (for overload arity narrowing & private-type-leak)
(method_declaration
  parameters: (formal_parameters
    (formal_parameter
      type: (_) @symbol.param.type
      name: (identifier) @symbol.param.name))) @symbol.node

; Generic type parameters
(class_declaration
  type_parameters: (type_parameters
    (type_parameter (type_identifier) @symbol.type_param))) @symbol.node

(interface_declaration
  type_parameters: (type_parameters
    (type_parameter (type_identifier) @symbol.type_param))) @symbol.node

(method_declaration
  type_parameters: (type_parameters
    (type_parameter (type_identifier) @symbol.type_param))) @symbol.node

; Annotations as markers
(method_declaration
  (modifiers (marker_annotation name: (_) @symbol.marker))) @symbol.node

(method_declaration
  (modifiers (annotation name: (_) @symbol.marker))) @symbol.node

(class_declaration
  (modifiers (marker_annotation name: (_) @symbol.marker))) @symbol.node

(class_declaration
  (modifiers (annotation name: (_) @symbol.marker))) @symbol.node
