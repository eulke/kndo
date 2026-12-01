; Member field access: `a.b`, `this.x`
(field_access
  object: (_) @ref.member.object
  field: (identifier) @ref.member.name) @ref.member.node

; Member method call: `a.foo(x, y)`
(method_invocation
  object: (_) @ref.member.object
  name: (identifier) @ref.member.name
  arguments: (argument_list) @ref.call.args) @ref.member.node

; Bare method call: `foo(x, y)` (no receiver object)
(method_invocation
  !object
  name: (identifier) @ref.call.callee
  arguments: (argument_list) @ref.call.args) @ref.call.node

; Object creation: `new Foo(x, y)`
(object_creation_expression
  type: (_) @ref.construct.type
  arguments: (argument_list) @ref.construct.args) @ref.construct.node

; Type references
(type_identifier) @ref.type

; Bare identifier references
(identifier) @ref.bare
