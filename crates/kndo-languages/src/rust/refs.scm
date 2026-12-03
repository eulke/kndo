; Field & method access: `a.b`, `a.b().c`, `self.x`, and tuple fields `self.0`
(field_expression
  value: (_) @ref.member.object
  field: (field_identifier) @ref.member.name) @ref.member.node

(field_expression
  value: (_) @ref.member.object
  field: (integer_literal) @ref.member.name) @ref.member.node

; Path-qualified value/method/variant access: `Foo::new`, `crate::a::b`, `std::io::Error`
(scoped_identifier
  path: (_) @ref.member.object
  name: (identifier) @ref.member.name) @ref.member.node

; Path-qualified type access: `std::path::PathBuf`, `crate::Model`
(scoped_type_identifier
  path: (_) @ref.member.object
  name: (type_identifier) @ref.member.name) @ref.member.node

; Struct literal field initializers: `User { name: x }` and shorthand `User { name }`
(struct_expression
  name: (_) @ref.member.object
  body: (field_initializer_list
    (field_initializer
      field: (field_identifier) @ref.member.name))) @ref.member.node

(struct_expression
  name: (_) @ref.member.object
  body: (field_initializer_list
    (shorthand_field_initializer
      (identifier) @ref.member.name))) @ref.member.node

; Struct pattern destructuring: `let User { name, age: a, .. } = u;` reads fields of `User`
(struct_pattern
  type: (_) @ref.member.object
  (field_pattern
    name: (field_identifier) @ref.member.name)) @ref.member.node

(struct_pattern
  type: (_) @ref.member.object
  (field_pattern
    (shorthand_field_identifier) @ref.member.name)) @ref.member.node

; Calls
(call_expression
  function: (_) @ref.call.callee
  arguments: (arguments) @ref.call.args) @ref.call.node

; Struct construction
(struct_expression
  name: (_) @ref.construct.type
  body: (field_initializer_list) @ref.construct.args) @ref.construct.node

; Type references
(type_identifier) @ref.type

; Shorthand struct field initializer `{ name }` reads `name`
(shorthand_field_initializer
  (identifier) @ref.bare)

; Bare identifier references
(identifier) @ref.bare
