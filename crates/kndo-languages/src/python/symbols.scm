; Classes
((class_definition
  name: (identifier) @symbol.name) @symbol.node
  (#set! kind "type"))

; Class inheritance (`class Foo(Bar, Baz):`)
((class_definition
  superclasses: (argument_list (identifier) @relation.target)) @relation.node
  (#set! relation "extends"))

((class_definition
  superclasses: (argument_list (attribute) @relation.target)) @relation.node
  (#set! relation "extends"))

((class_definition
  superclasses: (argument_list (subscript value: (_) @relation.target))) @relation.node
  (#set! relation "extends"))

; Methods inside classes (direct & decorated)
((class_definition
  body: (block
    (function_definition
      name: (identifier) @symbol.name
      return_type: (_)? @symbol.return_type) @symbol.node))
  (#set! kind "method"))

((class_definition
  body: (block
    (decorated_definition
      definition: (function_definition
        name: (identifier) @symbol.name
        return_type: (_)? @symbol.return_type) @symbol.node)))
  (#set! kind "method"))

; Class-level attributes / fields (`class Foo: x: int = 1`)
((class_definition
  body: (block
    (expression_statement
      (assignment
        left: (identifier) @symbol.name
        type: (_)? @symbol.type
        right: (_)? @symbol.init) @symbol.node)))
  (#set! kind "field"))

; Instance attributes assigned on `self` inside class methods (`self.config = ...`, including nested blocks)
; Guarded by `PythonLanguage::is_non_symbol_node` so only assignments inside class methods are emitted.
((expression_statement
  (assignment
    left: (attribute
      object: (identifier) @_self
      attribute: (identifier) @symbol.name)
    type: (_)? @symbol.type
    right: (_)? @symbol.init) @symbol.node)
  (#eq? @_self "self")
  (#set! kind "field"))

; Top-level & nested functions (methods above win deduplication by name_span)
((function_definition
  name: (identifier) @symbol.name
  return_type: (_)? @symbol.return_type) @symbol.node
  (#set! kind "function"))

; Module-level variables / constants (`FOO = 1`, `x: int = 2`)
((module
  (expression_statement
    (assignment
      left: (identifier) @symbol.name
      type: (_)? @symbol.type
      right: (_)? @symbol.init) @symbol.node))
  (#set! kind "variable"))

; PEP 695 type alias (`type MyList[T] = list[T]`)
((type_alias_statement
  left: (type (identifier) @symbol.name)
  right: (_) @symbol.type) @symbol.node
  (#set! kind "type"))

; Parameters attached to functions & methods
(function_definition
  parameters: (parameters (identifier) @symbol.param.name)) @symbol.node

(function_definition
  parameters: (parameters
    (typed_parameter (identifier) @symbol.param.name type: (_) @symbol.param.type))) @symbol.node

(function_definition
  parameters: (parameters
    (typed_parameter (dictionary_splat_pattern (identifier) @symbol.param.name) type: (_) @symbol.param.type))) @symbol.node

(function_definition
  parameters: (parameters
    (typed_parameter (list_splat_pattern (identifier) @symbol.param.name) type: (_) @symbol.param.type))) @symbol.node

(function_definition
  parameters: (parameters
    (default_parameter name: (identifier) @symbol.param.name))) @symbol.node

(function_definition
  parameters: (parameters
    (typed_default_parameter name: (identifier) @symbol.param.name type: (_) @symbol.param.type))) @symbol.node

; Decorators attached to functions & classes
(decorated_definition
  (decorator) @symbol.marker
  definition: (function_definition) @symbol.node)

(decorated_definition
  (decorator) @symbol.marker
  definition: (class_definition) @symbol.node)
