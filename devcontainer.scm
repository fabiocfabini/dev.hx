;; devcontainer.hx: open your project's Dev Container from inside Helix.
;;
;; Start `hx` as usual. When the folder has a Dev Container, a pop-up says so
;; and the status line shows "◇ local". `:devcontainer-reopen` asks whether to
;; attach, rebuild or rebuild without cache, starts the container in the
;; background (progress in the status line), then runs the container's editor
;; full screen inside this editor. Quitting it brings you back here.
;;
;; Everything runs in the plugin's native library (dc-native): Docker is the
;; only other requirement.
;;
;; Load from init.scm:
;;   (require "devcontainer-hx/devcontainer.scm")
;; Optional configuration:
;;   (devcontainer-configure! #:on-open 'toast        ; 'toast | 'ask | 'nothing
;;                            #:default-action 'ask   ; 'ask | 'attach
;;                            #:notifications #t
;;                            #:container-exclude '()  ; host plugins not to copy in
;;                            #:container-grammars '() ; extra grammars, e.g. '("zig")
;;                            #:ssh-agent #t        ; forward the host's SSH agent
;;                            #:git-credentials #t) ; container git asks the host's git
;; Optional keymap, Space x <key> (or another prefix under Space):
;;   (devcontainer-keymap!)                 ; or (devcontainer-keymap! #:prefix "d")
;;
;; The container's editor and shell run in ddt, the drop-down terminal. While
;; the container editor is open, ddt's key (C-\ by default, see
;; ddt-configure!) opens a shell in the container instead of on the host.

(require "helix/misc.scm")
(require "helix/editor.scm")
(require "helix/static.scm")
(require "helix/keymaps.scm")
(require-builtin helix/components)
(require (prefix-in helix. "helix/commands.scm"))
(require "devcontainer-hx/ui.scm")
(require "devcontainer-hx/native.scm")
(require "ddt/ddt.scm")

(provide devcontainer-reopen
         devcontainer-rebuild
         devcontainer-reopen-local
         devcontainer-status
         devcontainer-shell
         devcontainer-config
         devcontainer-log
         devcontainer-configure!
         devcontainer-keymap!
         devcontainer-keymap-from-env!
         inside-devcontainer?)

;; ---------------------------------------------------------------------------
;; Configuration

(define *on-open* 'toast)
(define *default-action* 'ask)

;;@doc
;; Configure devcontainer.hx (all keys optional).
(define (devcontainer-configure! #:on-open [on-open *on-open*]
                                 #:default-action [default-action *default-action*]
                                 #:notifications [notifications #t]
                                 #:container-exclude [container-exclude '()]
                                 #:container-grammars [container-grammars '()]
                                 #:ssh-agent [ssh-agent #t]
                                 #:git-credentials [git-credentials #t])
  (set! *on-open* on-open)
  (set! *default-action* default-action)
  (dc-notifications-enabled! notifications)
  (dc-set-container-exclude! (string-join container-exclude ","))
  (dc-set-container-grammars! (string-join container-grammars ","))
  (dc-set-ssh-agent! ssh-agent)
  (dc-set-git-credentials! git-credentials))

;; ---------------------------------------------------------------------------
;; Helpers

(define (dc-env name)
  (let ([r (maybe-get-env-var name)])
    (if (Ok? r) (Ok->value r) #f)))

(define (non-empty s)
  (and (string? s) (> (string-length s) 0) s))

(define (basename path)
  (let ([parts (filter non-empty (split-many path "/"))])
    (if (null? parts) path (last parts))))

(define (as-list v)
  (if (vector? v) (vector->list v) v))

;; The message of a caught error (without the quotes a string error gets).
(define (error-text err)
  (let* ([s (cond
              [(string? err) err]
              [(error-object? err) (error-object-message err)]
              [else (to-string err)])]
         [n (string-length s)])
    (if (and (>= n 2) (starts-with? s "\"") (ends-with? s "\""))
        (substring s 1 (- n 1))
        s)))

;; A dc-state result in words.
(define (state-label state)
  (string-append (cond
                   [(starts-with? state "running") "running"]
                   [(starts-with? state "stopped") "stopped"]
                   [else "not created yet"])
                 (if (ends-with? state "-changed")
                     " (the configuration changed since; :devcontainer-rebuild applies it)"
                     "")))

;; The message of a dc-state "error: ..." result.
(define (state-error state)
  (substring state 7 (string-length state)))

(define (inside-devcontainer?)
  (equal? (dc-env "HX_DEVCONTAINER") "1"))

;; ---------------------------------------------------------------------------
;; State and status-line badge

(define *root* #f) ;; workspace root (host)
(define *phase* 'idle) ;; 'idle | 'preparing | 'in-container
(define *job* #f)
(define *frame* 0)
(define SPINNER (list "⠋" "⠙" "⠹" "⠸" "⠼" "⠴" "⠦" "⠧" "⠇" "⠏"))

(define (step-label step)
  (cond
    [(equal? step "building-editor") "building the editor (first time only)"]
    [(equal? step "installing-editor") "installing the editor"]
    [(equal? step "pulling") "pulling the image"]
    [(equal? step "building") "building"]
    [(equal? step "removing") "removing the old container"]
    [(equal? step "probing") "reading the environment"]
    [(equal? step "running-lifecycle") "running lifecycle commands"]
    [(equal? step "syncing-config") "copying your config"]
    [else "starting"]))

(define (badge-text)
  (cond
    [(inside-devcontainer?)
     (string-append " ◆ dev container: "
                    (basename (or (dc-env "HX_DEVCONTAINER_HOST_WORKSPACE") (get-helix-cwd)))
                    " ")]
    [(not *root*) ""]
    [(equal? *phase* 'preparing)
     (string-append " "
                    (list-ref SPINNER (modulo *frame* (length SPINNER)))
                    " dev container: "
                    (step-label (if *job* (dc-job-step *job*) ""))
                    " ")]
    [(equal? *phase* 'in-container) " ◈ in dev container "]
    [else " ◇ local "]))

(define (badge-element)
  (status-element (lambda (_doc-id _focused?)
                    (let ([t (badge-text)])
                      (if (equal? t "") '() (list (span t (theme-scope-ref "ui.statusline.select"))))))))

;; ---------------------------------------------------------------------------
;; Reopen flow

;; "path:line:col" of the focused document when it lives in the workspace.
(define (current-location root)
  (let* ([doc (editor->doc-id (editor-focus))]
         [path (editor-document->path doc)])
    (if (and (string? path) (starts-with? path (string-append root "/")))
        (string-append path
                       ":"
                       (number->string (+ 1 (get-current-line-number)))
                       ":"
                       (number->string (+ 1 (get-current-column-number))))
        #f)))

;; Reload documents that changed on disk, but never ones with unsaved edits.
(define (reload-clean-documents!)
  (for-each (lambda (doc)
              (when (and (editor-document->path doc) (not (editor-document-dirty? doc)))
                (editor-document-reload doc)))
            (editor-all-documents)))

(define (back-on-host! code)
  (set! *phase* 'idle)
  (reload-clean-documents!)
  (if (equal? code 75)
      (begin
        (dc-notify "Rebuilding the dev container…")
        (start! *root* "rebuild"))
      (dc-notify "Back on the host." #:duration 3000)))

(define (open-container-editor!)
  (let* ([loc (current-location *root*)]
         [argv (as-list (dc-job-editor-argv *job* (if loc (list loc) '())))])
    (set! *phase* 'in-container)
    (when (dc-job-config-changed? *job*)
      (dc-notify "devcontainer.json or the Dockerfile changed since this container was built.\n:devcontainer-rebuild applies it."
                 #:severity 'warning
                 #:duration 8000))
    (with-handler (lambda (err)
                    (set! *phase* 'idle)
                    (dc-notify (string-append "The container editor couldn't be started: "
                                              (error-text err))
                               #:severity 'error
                               #:duration 10000))
                  (ddt-open-fullscreen! argv
                                        back-on-host!
                                        ;; :devcontainer-shell in the container editor.
                                        #:on-request
                                        (lambda (name)
                                          (when (equal? name "shell")
                                            (devcontainer-shell)))))))

(define (poll! job)
  (enqueue-thread-local-callback-with-delay
   150
   (lambda ()
     (set! *frame* (+ *frame* 1))
     (cond
       [(not (dc-job-done? job)) (poll! job)]
       [(dc-job-error job)
        (set! *phase* 'idle)
        (dc-notify (dc-job-error job) #:severity 'error #:duration 12000)]
       [else (open-container-editor!)]))))

(define (start! root mode)
  (set! *root* root)
  (set! *phase* 'preparing)
  (set! *job* (dc-start root mode))
  (poll! *job*))

(define (menu-choices state)
  (list (list (cond
                [(starts-with? state "running") "Attach to the running container"]
                [(equal? state "absent") "Build and open the container"]
                [else "Start and open the container"])
              "attach")
        (list "Rebuild the container" "rebuild")
        (list "Rebuild without cache" "no-cache")
        (list "Cancel" #f)))

(define (workspace-root)
  (or (dc-find-root (get-helix-cwd)) *root*))

;;@doc
;; Reopen this project in its dev container: choose attach / rebuild /
;; rebuild without cache, start it in the background, then run the
;; container's editor full screen here. Quitting it returns you here.
(define (devcontainer-reopen)
  (cond
    [(inside-devcontainer?)
     (dc-notify "Already inside the dev container.\n:devcontainer-rebuild rebuilds it." #:severity 'warning)]
    [(equal? *phase* 'preparing) (dc-notify "The dev container is already starting." #:severity 'warning)]
    [(equal? *phase* 'in-container) (dc-notify "The dev container editor is already open." #:severity 'warning)]
    [else
     (let ([root (workspace-root)])
       (if (not root)
           (dc-notify (string-append "No .devcontainer/devcontainer.json above " (get-helix-cwd)) #:severity 'error)
           (let* ([state (dc-state root)]
                  [trusted? (dc-trusted? root)]
                  [choices (menu-choices state)]
                  [go (lambda (mode)
                        (unless trusted?
                          (dc-trust! root))
                        (start! root mode))])
             (cond
               [(starts-with? state "error: ")
                (dc-notify (state-error state) #:severity 'error #:duration 10000)]
               [(and trusted? (equal? *default-action* 'attach)) (go "attach")]
               [else
                (dc-menu (string-append "Dev Container: " (basename root))
                         (map car choices)
                         (lambda (i)
                           (let ([mode (and i (cadr (list-ref choices i)))])
                             (when mode
                               (go mode))))
                         #:lines
                         (append (if trusted?
                                     '()
                                     (list "This workspace is not trusted yet. Opening it runs"
                                           "the project's container build and lifecycle commands."))
                                 (if (ends-with? state "-changed")
                                     (list "The configuration changed since the container was built.")
                                     '())))]))))]))

;;@doc
;; Inside the container: quit this editor and have the host rebuild the
;; container (unsaved changes block it, as with :quit). On the host: open the
;; reopen menu.
(define (devcontainer-rebuild)
  (if (inside-devcontainer?)
      (helix.cquit "75")
      (devcontainer-reopen)))

;;@doc
;; Inside the container: quit back to the host editor.
(define (devcontainer-reopen-local)
  (if (inside-devcontainer?)
      (helix.quit-all)
      (dc-notify "Already on the host." #:severity 'warning)))

;; ---------------------------------------------------------------------------
;; Other commands

;;@doc
;; Show where this editor runs and the container state.
(define (devcontainer-status)
  (dc-notify
   (if (inside-devcontainer?)
       (string-append "Inside the dev container\nWorkspace: "
                      (or (dc-env "HX_DEVCONTAINER_WORKSPACE") (get-helix-cwd))
                      "\nHost folder: "
                      (or (dc-env "HX_DEVCONTAINER_HOST_WORKSPACE") "unknown"))
       (let ([root (workspace-root)])
         (if root
             (string-append "On the host. Workspace: "
                            root
                            (let ([state (dc-state root)])
                              (if (starts-with? state "error: ")
                                  (string-append "\nContainer: unknown\n" (state-error state))
                                  (string-append "\nContainer: " (state-label state))))
                            "\nTrusted: "
                            (if (dc-trusted? root) "yes" "no")
                            (let ([agent (if *job* (dc-job-ssh-agent *job*) "")])
                              (if (equal? agent "")
                                  ""
                                  (string-append "\nSSH agent: " agent)))
                            (let ([git (if *job* (dc-job-git *job*) "")])
                              (if (equal? git "")
                                  ""
                                  (string-append "\nGit: " git))))
             (string-append "On the host. No dev container config above " (get-helix-cwd)))))
   #:duration 8000))

;; The container has been started (or attached to) without errors.
(define (container-ready?)
  (and *job* (dc-job-done? *job*) (not (dc-job-error *job*))))

;; While the container editor is open, ddt's toggle key opens a shell in the
;; container. Its shells stay in ddt's tabs after you return to the host.
(ddt-register-profile! "container"
                       #:label "container"
                       #:argv (lambda () (as-list (dc-job-shell-argv *job*)))
                       #:active? (lambda () (and (equal? *phase* 'in-container) (container-ready?))))

;;@doc
;; Show or hide a login shell in this project's dev container, in ddt's
;; drop-down terminal (ddt's key does the same while the container editor is
;; open). The container must have been opened with :devcontainer-reopen.
(define (devcontainer-shell)
  (cond
    [(inside-devcontainer?)
     ;; The host editor draws this editor and owns the terminal: ask it.
     (unless (ddt-request-host! "shell")
       (dc-notify "Can't reach the host editor." #:severity 'warning))]
    [(not (container-ready?))
     (dc-notify "Open the dev container first (:devcontainer-reopen)." #:severity 'warning)]
    [else (ddt-toggle-profile! "container")]))

;;@doc
;; Open the resolved devcontainer.json in a buffer.
(define (devcontainer-config)
  (let* ([root (workspace-root)]
         [cfg (and root (dc-config-file root))])
    (if cfg
        (helix.open cfg)
        (dc-notify (string-append "No dev container configuration above " (get-helix-cwd)) #:severity 'error))))

;;@doc
;; Open the log of the last container start.
(define (devcontainer-log)
  (let* ([root (workspace-root)]
         [log (and root (dc-log-path root))])
    (if (and log (is-file? log))
        (helix.open log)
        (dc-notify "No dev container log yet." #:severity 'warning))))

;; ---------------------------------------------------------------------------
;; Optional keymap

;;@doc
;; Bind the commands under Space <prefix> (default Space x) in normal mode:
;; o reopen, s shell, r rebuild, l reopen-local, i status, g log, c config.
;; The container editor gets the same keys.
(define (devcontainer-keymap! #:prefix [prefix "x"])
  (dc-set-keymap-prefix! prefix)
  (add-global-keybinding
   (hash "normal"
         (hash "space"
               (hash prefix
                     (hash "o" ":devcontainer-reopen"
                           "s" ":devcontainer-shell"
                           "r" ":devcontainer-rebuild"
                           "l" ":devcontainer-reopen-local"
                           "i" ":devcontainer-status"
                           "g" ":devcontainer-log"
                           "c" ":devcontainer-config"))))))

;;@doc
;; Used by the container editor's managed init.scm: bind the keymap when the
;; host editor uses it (HX_DEVCONTAINER_KEYMAP holds its prefix).
(define (devcontainer-keymap-from-env!)
  (let ([prefix (dc-env "HX_DEVCONTAINER_KEYMAP")])
    (when (and prefix (not (equal? prefix "")))
      (devcontainer-keymap! #:prefix prefix))))

;; ---------------------------------------------------------------------------
;; Start-up: badge and the "this folder has a Dev Container" hint

(define (on-start!)
  (push-status-element! 'left (badge-element))
  ;; In the container editor, ddt's key never arrives (the host's ddt takes
  ;; it), but :ddt-toggle typed there should still open the host's terminal.
  (when (inside-devcontainer?)
    (ddt-set-delegate! devcontainer-shell))
  (cond
    [(inside-devcontainer?)
     (dc-notify (string-append "Dev Container ready: "
                               (basename (or (dc-env "HX_DEVCONTAINER_HOST_WORKSPACE") (get-helix-cwd)))
                               "\n:q returns to the host editor.")
                #:duration 4000)]
    [else
     (set! *root* (dc-find-root (get-helix-cwd)))
     (when *root*
       (cond
         [(equal? *on-open* 'toast)
          (dc-notify "This folder has a Dev Container.\nRun :devcontainer-reopen to open it." #:duration 6000)]
         [(equal? *on-open* 'ask) (devcontainer-reopen)]
         [else void]))]))

;; Delayed so init.scm's devcontainer-configure! has run first.
(enqueue-thread-local-callback-with-delay 500 on-start!)
