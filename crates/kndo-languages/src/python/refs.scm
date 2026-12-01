; Attribute access: `obj.attr`, `self.x`, `mod.func`
(attribute
  object: (_) @ref.member.object
  attribute: (identifier) @ref.member.name) @ref.member.node

; Calls: `foo(a, b)`, `obj.method(x)`
(call
  function: (_) @ref.call.callee
  arguments: (argument_list) @ref.call.args) @ref.call.node

; Type annotations: `x: User`, `-> Response`
(type (identifier) @ref.type)

; Bare identifier references
(identifier) @ref.bare
