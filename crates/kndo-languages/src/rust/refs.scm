; Field & method access: `a.b`, `a.b().c`, `self.x`
(field_expression
  value: (_) @ref.member.object
  field: (field_identifier) @ref.member.name) @ref.member.node

; Path-qualified value/method/variant access: `Foo::new`, `crate::a::b`, `std::io::Error`
(scoped_identifier
  path: (_) @ref.member.object
  name: (identifier) @ref.member.name) @ref.member.node

; Path-qualified type access: `std::path::PathBuf`, `crate::Model`
(scoped_type_identifier
  path: (_) @ref.member.object
  name: (type_identifier) @ref.member.name) @ref.member.node

; Struct literal field initializers: `User { name: x }` -> `name` is a field of `User`
(struct_expression
  name: (_) @ref.member.object
  body: (field_initializer_list
    (field_initializer
      field: (field_identifier) @ref.member.name))) @ref.member.node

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
