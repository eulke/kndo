; Member / package-qualified access: `a.b`, `pkg.Func`, `a.b().c`
(selector_expression
  operand: (_) @ref.member.object
  field: (field_identifier) @ref.member.name) @ref.member.node

; Package-qualified type references: `testing.T`, `http.Request`, `binding.Binding`
(qualified_type
  package: (package_identifier) @ref.member.object
  name: (type_identifier) @ref.member.name) @ref.member.node

; Struct composite literal field keys: `Param{Key: k, Value: v}` -> `Key` is a field of `Param`
(composite_literal
  type: (_) @ref.member.object
  body: (literal_value
    (keyed_element
      key: (literal_element (identifier) @ref.member.name)))) @ref.member.node

; Calls
(call_expression
  function: (_) @ref.call.callee
  arguments: (argument_list) @ref.call.args) @ref.call.node

; Composite literals: `User{Name: "a"}`, `pkg.Config{}`
(composite_literal
  type: (_) @ref.construct.type
  body: (literal_value) @ref.construct.args) @ref.construct.node

; Type references
(type_identifier) @ref.type

; Bare identifier references (locals & binders are filtered automatically by kndo-syntax)
(identifier) @ref.bare
