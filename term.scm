;; devcontainer.hx embedded terminal: draws a dc-native PTY inside Helix,
;; either full screen (the container editor) or as a pane docked at the
;; bottom (the shell). One reserved key (C-\ by default) toggles the shell
;; pane from anywhere, including from inside the container editor.
(require-builtin helix/components)
(require "helix/misc.scm")
(require "helix/editor.scm")

(require "devcontainer-hx/native.scm")

(provide term-open!
         term-pane-toggle!
         term-pane-close!
         term-set-host-key!
         term-set-host-key-handler!)

;; term: native handle; on-exit: (lambda (code) ...); shown?: component
;; pushed; idle: polls without output; layout: 'full | 'pane; name: the
;; component name.
(struct TermView (term on-exit shown? idle layout name rect) #:mutable)

;; The reserved host key: a character pressed with Ctrl.
(define *host-key* #\\)
(define *host-key-handler* (lambda () void))

;;@doc
;; Change the reserved key (a character used with Ctrl), e.g. #\t for C-t.
(define (term-set-host-key! ch)
  (set! *host-key* ch))

(define (term-set-host-key-handler! f)
  (set! *host-key-handler* f))

(define (nth v i)
  (if (vector? v) (vector-ref v i) (list-ref v i)))

(define (as-list v)
  (if (vector? v) (vector->list v) v))

;; -1 default, 0-255 indexed, 256 + 0xRRGGBB truecolour
(define (->color n)
  (cond
    [(< n 0) #f]
    [(< n 256) (Color/Indexed n)]
    [else
     (let ([v (- n 256)])
       (Color/rgb (quotient v 65536) (modulo (quotient v 256) 256) (modulo v 256)))]))

(define (flag? flags bit)
  (odd? (quotient flags bit)))

(define (run-style fg bg flags)
  (let* ([s (style)]
         [s (let ([c (->color fg)]) (if c (style-fg s c) s))]
         [s (let ([c (->color bg)]) (if c (style-bg s c) s))]
         [s (if (flag? flags 1) (style-with-bold s) s)]
         [s (if (flag? flags 2) (style-with-italics s) s)]
         [s (if (flag? flags 4) (style-underline-style s Underline/Line) s)]
         [s (if (flag? flags 8) (style-with-reversed s) s)])
    s))

;; The pane takes the bottom 40% (at least 6 rows); its first row is a title.
(define (pane-rect rect)
  (let* ([h (area-height rect)]
         [ph (min h (max 6 (quotient (* h 2) 5)))])
    (area (area-x rect) (+ (area-y rect) (- h ph)) (area-width rect) ph)))

(define (term-rect state rect)
  (if (equal? (TermView-layout state) 'pane)
      (let ([p (pane-rect rect)])
        (area (area-x p) (+ 1 (area-y p)) (area-width p) (max 1 (- (area-height p) 1))))
      rect))

(define (render state rect buf)
  (define t (TermView-term state))
  (define r (term-rect state rect))
  (set-TermView-rect! state r)
  (when (equal? (TermView-layout state) 'pane)
    (let ([p (pane-rect rect)]
          [title-style (theme-scope-ref "ui.statusline")])
      (buffer/clear buf p)
      (frame-set-string! buf
                         (area-x p)
                         (area-y p)
                         (let ([title (string-append " ◆ dev container shell   C-"
                                                     (string *host-key*)
                                                     " hides it, `exit` closes it ")])
                           (string-append title
                                          (make-string (max 0 (- (area-width p) (string-length title)))
                                                       #\space)))
                         title-style)))
  (term-resize! t (area-height r) (area-width r))
  (buffer/clear buf r)
  (define x0 (area-x r))
  (define y0 (area-y r))
  (for-each (lambda (run)
              (frame-set-string! buf
                                 (+ x0 (nth run 1))
                                 (+ y0 (nth run 0))
                                 (nth run 2)
                                 (run-style (nth run 3) (nth run 4) (nth run 5))))
            (as-list (term-runs t))))

(define (cursor state rect)
  (let ([c (term-cursor (TermView-term state))]
        [r (term-rect state rect)])
    (if (nth c 2)
        (position (+ (area-y r) (nth c 0)) (+ (area-x r) (nth c 1)))
        #f)))

(define key-names
  (list (cons key-event-enter? "enter")
        (cons key-event-tab? "tab")
        (cons key-event-backspace? "backspace")
        (cons key-event-escape? "escape")
        (cons key-event-up? "up")
        (cons key-event-down? "down")
        (cons key-event-left? "left")
        (cons key-event-right? "right")
        (cons key-event-home? "home")
        (cons key-event-end? "end")
        (cons key-event-insert? "insert")
        (cons key-event-delete? "delete")
        (cons key-event-page-up? "page-up")
        (cons key-event-page-down? "page-down")))

(define (key-name event)
  (let loop ([ks key-names])
    (cond
      [(null? ks)
       (let floop ([n 1])
         (cond
           [(> n 12) #f]
           [(key-event-F? event n) (string-append "f" (number->string n))]
           [else (floop (+ n 1))]))]
      [((car (car ks)) event) (cdr (car ks))]
      [else (loop (cdr ks))])))

;; Legacy terminals send C-\ C-] C-^ C-_ as 0x1c-0x1f, which crossterm
;; reports as C-4 .. C-7.
(define (legacy-alias ch)
  (cond
    [(equal? ch #\\) #\4]
    [(equal? ch #\]) #\5]
    [(equal? ch #\^) #\6]
    [(equal? ch #\_) #\7]
    [else ch]))

(define (host-key? ch mods)
  (and ch (flag? mods 2) (or (equal? ch *host-key*) (equal? ch (legacy-alias *host-key*)))))

(define (handle-event state event)
  (define t (TermView-term state))
  (cond
    [(paste-event? event) (term-paste! t (paste-event-string event))]
    [(mouse-event? event)
     (let ([kind (event-mouse-kind event)]
           [r (TermView-rect state)])
       (when (and kind r)
         (let ([row (- (event-mouse-row event) (area-y r))]
               [col (- (event-mouse-col event) (area-x r))])
           (when (and (>= row 0) (>= col 0) (< row (area-height r)) (< col (area-width r)))
             (term-mouse! t kind row col (or (key-event-modifier event) 0))))))]
    [(key-event? event)
     (let ([ch (key-event-char event)]
           [mods (or (key-event-modifier event) 0)])
       (cond
         [(host-key? ch mods) (*host-key-handler*)]
         [ch (term-key! t "char" (string ch) mods)]
         [else
          (let ([name (key-name event)])
            (when name
              (term-key! t name "" mods)))]))])
  (set-TermView-idle! state 0)
  event-result/consume)

(define (show! state)
  (set-TermView-shown?! state #t)
  (push-component! (new-component! (TermView-name state)
                                    state
                                    render
                                    (hash "handle_event" handle-event "cursor" cursor))))

(define (hide! state)
  (when (TermView-shown? state)
    (set-TermView-shown?! state #f)
    (pop-last-component-by-name! (TermView-name state))))

;; Poll the PTY: fast while output flows, slower when idle. Every callback
;; makes Helix redraw, so idle polling stays at 10/s.
(define (poll! state)
  (define t (TermView-term state))
  (define code (term-exit-code t))
  (cond
    [code
     (hide! state)
     ((TermView-on-exit state) code)]
    [else
     (if (term-take-dirty! t)
         (set-TermView-idle! state 0)
         (set-TermView-idle! state (+ 1 (TermView-idle state))))
     ;; The editor inside asked for the shell pane (:devcontainer-shell there).
     (let ([req (term-take-request! t)])
       (when (equal? req "shell")
         (*host-key-handler*)))
     (enqueue-thread-local-callback-with-delay (if (< (TermView-idle state) 30) 16 100)
                                               (lambda () (poll! state)))]))

;;@doc
;; Run argv in a full-screen embedded terminal. on-exit gets the exit code.
(define (term-open! argv on-exit)
  (define state (TermView (term-spawn argv 24 80) on-exit #f 0 'full "devcontainer-term" #f))
  (show! state)
  (poll! state))

;; The shell pane: one terminal, kept alive while hidden.
(define *pane* #f)

;;@doc
;; Show or hide the shell pane. make-argv is called to start a new shell
;; when there is none (or the last one exited).
(define (term-pane-toggle! make-argv)
  (cond
    [(and *pane* (TermView-shown? *pane*)) (hide! *pane*)]
    [*pane* (show! *pane*)]
    [else
     (let ([argv (make-argv)])
       (when (and argv (not (null? argv)))
         (set! *pane*
               (TermView (term-spawn argv 10 80)
                         (lambda (_code) (set! *pane* #f))
                         #f
                         0
                         'pane
                         "devcontainer-shell"
                         #f))
         (show! *pane*)
         (poll! *pane*)))]))

;;@doc
;; Close the shell pane and end its shell.
(define (term-pane-close!)
  (when *pane*
    (term-kill! (TermView-term *pane*))))
