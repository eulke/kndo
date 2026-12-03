; Member expressions: `a.b`, `this.x`, `a.b().c`
(member_expression
  object: (_) @ref.member.object
  property: (property_identifier) @ref.member.name) @ref.member.node

; Qualified / namespace member type references: `ns.Foo`, `a.b.Foo`
(nested_type_identifier
  module: (_) @ref.member.object
  name: (type_identifier) @ref.member.name) @ref.member.node

(nested_identifier
  object: (_) @ref.member.object
  property: (property_identifier) @ref.member.name) @ref.member.node

; Typed destructured object patterns: `({ a, b = 1, c: localC }: Opts)` and `const { a }: Opts = x`
(required_parameter
  pattern: (object_pattern
    [
      (shorthand_property_identifier_pattern) @ref.member.name
      (object_assignment_pattern
        left: (shorthand_property_identifier_pattern) @ref.member.name)
      (pair_pattern
        key: (property_identifier) @ref.member.name)
    ])
  type: (type_annotation
    [(type_identifier) (nested_type_identifier) (generic_type)] @ref.member.object)) @ref.member.node

(optional_parameter
  pattern: (object_pattern
    [
      (shorthand_property_identifier_pattern) @ref.member.name
      (object_assignment_pattern
        left: (shorthand_property_identifier_pattern) @ref.member.name)
      (pair_pattern
        key: (property_identifier) @ref.member.name)
    ])
  type: (type_annotation
    [(type_identifier) (nested_type_identifier) (generic_type)] @ref.member.object)) @ref.member.node

(variable_declarator
  name: (object_pattern
    [
      (shorthand_property_identifier_pattern) @ref.member.name
      (object_assignment_pattern
        left: (shorthand_property_identifier_pattern) @ref.member.name)
      (pair_pattern
        key: (property_identifier) @ref.member.name)
    ])
  type: (type_annotation
    [(type_identifier) (nested_type_identifier) (generic_type)] @ref.member.object)) @ref.member.node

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
