;; devcontainer.hx embedded terminal: draws a dc-native PTY inside Helix.
(require-builtin helix/components)
(require "helix/misc.scm")
(require "helix/editor.scm")

(require "devcontainer-hx/native.scm")

(provide term-open!)

;; term: the native handle; on-exit: (lambda (code) ...); open?: still shown.
(struct TermView (term on-exit open? idle) #:mutable)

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
         [s (if (flag? flags 8) (style-with-reversed s) s)])
    s))

(define (render state rect buf)
  (define t (TermView-term state))
  (term-resize! t (area-height rect) (area-width rect))
  (buffer/clear buf rect)
  (define x0 (area-x rect))
  (define y0 (area-y rect))
  (for-each (lambda (r)
              (frame-set-string! buf
                                 (+ x0 (nth r 1))
                                 (+ y0 (nth r 0))
                                 (nth r 2)
                                 (run-style (nth r 3) (nth r 4) (nth r 5))))
            (as-list (term-runs t))))

(define (cursor state rect)
  (let ([c (term-cursor (TermView-term state))])
    (if (nth c 2)
        (position (+ (area-y rect) (nth c 0)) (+ (area-x rect) (nth c 1)))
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

(define (handle-event state event)
  (define t (TermView-term state))
  (cond
    [(paste-event? event) (term-paste! t (paste-event-string event))]
    [(key-event? event)
     (let ([ch (key-event-char event)]
           [mods (or (key-event-modifier event) 0)])
       (if ch
           (term-key! t "char" (string ch) mods)
           (let ([name (key-name event)])
             (when name
               (term-key! t name "" mods)))))])
  (set-TermView-idle! state 0)
  event-result/consume)

;; Poll the PTY: fast while output flows, slower when idle. Every callback
;; makes Helix redraw, so idle polling stays at 10/s.
(define (poll! state)
  (define t (TermView-term state))
  (define code (term-exit-code t))
  (cond
    [code
     (set-TermView-open?! state #f)
     (pop-last-component-by-name! "devcontainer-term")
     ((TermView-on-exit state) code)]
    [else
     (if (term-take-dirty! t)
         (set-TermView-idle! state 0)
         (set-TermView-idle! state (+ 1 (TermView-idle state))))
     (enqueue-thread-local-callback-with-delay (if (< (TermView-idle state) 30) 16 100)
                                               (lambda () (poll! state)))]))

;;@doc
;; Run argv in a full-screen embedded terminal. on-exit gets the exit code.
(define (term-open! argv on-exit)
  (define t (term-spawn argv 24 80))
  (define state (TermView t on-exit #t 0))
  (push-component! (new-component! "devcontainer-term"
                                    state
                                    render
                                    (hash "handle_event" handle-event "cursor" cursor)))
  (poll! state))
