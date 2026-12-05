;; devcontainer.hx: the native library (dc-native), loaded once.
(#%require-dylib "libdc_native"
                 (only-in term-spawn
                          term-key!
                          term-paste!
                          term-resize!
                          term-take-dirty!
                          term-exit-code
                          term-cursor
                          term-runs
                          term-kill!))

(provide term-spawn
         term-key!
         term-paste!
         term-resize!
         term-take-dirty!
         term-exit-code
         term-cursor
         term-runs
         term-kill!)
