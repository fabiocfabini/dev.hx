;; devcontainer.hx: the native library (dc-native), loaded once.
(#%require-dylib "libdc_native"
                 (only-in term-spawn
                          term-key!
                          term-mouse!
                          term-take-request!
                          dc-request-host!
                          term-paste!
                          term-resize!
                          term-take-dirty!
                          term-exit-code
                          term-cursor
                          term-runs
                          term-kill!
                          dc-find-root
                          dc-config-file
                          dc-trusted?
                          dc-trust!
                          dc-state
                          dc-log-path
                          dc-start
                          dc-job-step
                          dc-job-done?
                          dc-job-error
                          dc-job-config-changed?
                          dc-job-editor-argv
                          dc-job-shell-argv
                          dc-set-keymap-prefix!
                          dc-set-container-exclude!))

(provide term-spawn
         term-key!
         term-mouse!
         term-take-request!
         dc-request-host!
         term-paste!
         term-resize!
         term-take-dirty!
         term-exit-code
         term-cursor
         term-runs
         term-kill!
         dc-find-root
         dc-config-file
         dc-trusted?
         dc-trust!
         dc-state
         dc-log-path
         dc-start
         dc-job-step
         dc-job-done?
         dc-job-error
         dc-job-config-changed?
         dc-job-editor-argv
         dc-job-shell-argv
         dc-set-keymap-prefix!
         dc-set-container-exclude!)
