;; devcontainer.hx: the native library (dc-native), loaded once.
(#%require-dylib "libdc_native"
                 (only-in dc-find-root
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
                          dc-job-ssh-agent
                          dc-set-ssh-agent!
                          dc-job-git
                          dc-set-git-credentials!
                          dc-set-keymap-prefix!
                          dc-set-container-exclude!
                          dc-set-container-grammars!))

(provide dc-find-root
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
         dc-job-ssh-agent
         dc-set-ssh-agent!
         dc-job-git
         dc-set-git-credentials!
         dc-set-keymap-prefix!
         dc-set-container-exclude!
         dc-set-container-grammars!)
