; CSS custom properties (`--primary: #000;`)
((declaration
  (property_name) @symbol.name) @symbol.node
  (#match? @symbol.name "^--")
  (#set! kind "constant"))

; Keyframe animations (`@keyframes fadeIn { ... }`)
((keyframes_statement
  (keyframes_name) @symbol.name) @symbol.node
  (#set! kind "type"))

; Class selectors (`.btn-primary`, `.card`)
((class_selector
  (class_name) @symbol.name) @symbol.node
  (#set! kind "variable"))
