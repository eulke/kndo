; Member expressions: `a.b`, `this.x`, `a.b().c`
(member_expression
  object: (_) @ref.member.object
  property: (property_identifier) @ref.member.name) @ref.member.node

; Calls
(call_expression
  function: (_) @ref.call.callee
  arguments: (arguments) @ref.call.args) @ref.call.node

; Constructor calls: `new Foo(a, b)`
(new_expression
  constructor: (_) @ref.construct.type
  arguments: (arguments)? @ref.construct.args) @ref.construct.node

; Type references
(type_identifier) @ref.type

; Shorthand object property references: `{ foo }` reads `foo`
(shorthand_property_identifier) @ref.bare

; Bare identifier references
(identifier) @ref.bare
