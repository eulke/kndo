; Member access: `a.b`, `a.b().c`, `this.x`
(navigation_expression
  . (_) @ref.member.object
  (identifier) @ref.member.name .) @ref.member.node

; Calls: `foo(x)`, `a.foo(x)`
(call_expression
  . (_) @ref.call.callee
  (value_arguments) @ref.call.args) @ref.call.node

; Type references
(user_type
  (identifier) @ref.type)

; Bare identifier references
(identifier) @ref.bare
