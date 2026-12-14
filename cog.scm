(define package-name 'devcontainer-hx)
(define version "0.1.0")

;; notify.hx draws the pop-up notifications; ddt.hx is the terminal the
;; container's editor and shell run in.
(define dependencies
  '((#:name notify #:git-url "https://github.com/chuwy/notify.hx.git" #:sha "0a328073e6d3e5041346374ae747c275ab8ce746")
    (#:name ddt #:git-url "https://github.com/fabiocfabini/ddt.hx.git" #:sha "fecb10b468fb63c0893d766e0ab0738b37075567")))

;; The native library (dc-native): the container engine. forge builds it
;; with cargo-steel-lib into $STEEL_HOME/native.
(define dylibs '((#:name "dc-native" #:workspace-root "." #:subdir "crates/dc-native")))
