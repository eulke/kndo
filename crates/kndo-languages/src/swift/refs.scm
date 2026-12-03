; Member navigation: `obj.prop`, `self.session`, `a.b().c` (skip metatype `.self` and `.Type`)
((navigation_expression
  target: (_) @ref.member.object
  suffix: (navigation_suffix suffix: (simple_identifier) @ref.member.name)) @ref.member.node
  (#not-eq? @ref.member.name "self")
  (#not-eq? @ref.member.name "Type"))

; Qualified enum case patterns: `case Foo.bar:`
(pattern
  (user_type) @ref.member.object
  "."
  (simple_identifier) @ref.member.name) @ref.member.node

; Leading-dot implicit member expressions (`.initial`, `.list(words)`, `case .normal:`)
(prefix_expression
  operation: "."
  target: (simple_identifier) @ref.implicit.name) @ref.implicit.node

(prefix_expression
  operation: "."
  target: (call_expression
    (simple_identifier) @ref.implicit.name
    (call_suffix (value_arguments) @ref.implicit.args))) @ref.implicit.node

(pattern
  .
  "."
  .
  (simple_identifier) @ref.implicit.name) @ref.implicit.node

(pattern
  .
  "case"
  .
  "."
  .
  (simple_identifier) @ref.implicit.name) @ref.implicit.node

; Calls with argument list and/or trailing closure: `foo(a: 1)`, `items.map { ... }`
(call_expression
  (_) @ref.call.callee
  (call_suffix (value_arguments) @ref.call.args)) @ref.call.node

(call_expression
  (_) @ref.call.callee
  (call_suffix (lambda_literal))) @ref.call.node

; Type references (skip metatype `.Type` / `.Protocol` keywords)
((type_identifier) @ref.type
  (#not-eq? @ref.type "Type")
  (#not-eq? @ref.type "Protocol"))

; Bare identifier references
(simple_identifier) @ref.bare
