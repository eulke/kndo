; Member navigation: `obj.prop`, `self.session`, `a.b().c` (skip metatype `.self`)
((navigation_expression
  target: (_) @ref.member.object
  suffix: (navigation_suffix suffix: (simple_identifier) @ref.member.name)) @ref.member.node
  (#not-eq? @ref.member.name "self"))

; Calls with argument list: `foo(a: 1, b: 2)`
(call_expression
  (_) @ref.call.callee
  (call_suffix (value_arguments) @ref.call.args)) @ref.call.node

; Type references
(type_identifier) @ref.type

; Bare identifier references
(simple_identifier) @ref.bare
