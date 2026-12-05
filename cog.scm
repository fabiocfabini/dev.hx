(define package-name 'devcontainer-hx)
(define version "0.1.0")

(define dependencies '())

;; The native library (dc-native): the container engine and the embedded
;; terminal. forge builds it with cargo-steel-lib into $STEEL_HOME/native.
(define dylibs '((#:name "dc-native" #:workspace-root "." #:subdir "crates/dc-native")))
