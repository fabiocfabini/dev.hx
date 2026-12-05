(define package-name 'devcontainer-hx)
(define version "0.1.0")

;; notify.hx draws the pop-up notifications.
(define dependencies
  '((#:name notify #:git-url "https://github.com/chuwy/notify.hx.git" #:sha "0a328073e6d3e5041346374ae747c275ab8ce746")))

;; The native library (dc-native): the container engine and the embedded
;; terminal. forge builds it with cargo-steel-lib into $STEEL_HOME/native.
(define dylibs '((#:name "dc-native" #:workspace-root "." #:subdir "crates/dc-native")))
