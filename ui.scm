;; devcontainer.hx UI helpers: a small choice menu and notifications.
;;
;;   (dc-menu "Title" '("First" "Second") (lambda (index-or-#f) ...))
;;   (dc-notify "message" #:severity 'info|'warning|'error #:title "..." #:duration ms)

(require-builtin helix/components)
(require "helix/misc.scm")
(require "notify/notify.scm")

(provide dc-menu
         dc-notify
         dc-notifications-enabled!)

;; ---------------------------------------------------------------------------
;; Notifications (notify.hx pop-ups, or the status line when disabled)

(define *notifications* #t)

;;@doc
;; Turn pop-up notifications on (#t) or off (#f: messages go to the status line).
(define (dc-notifications-enabled! on?)
  (set! *notifications* on?))

(define (dc-notify msg #:severity [severity 'info] #:title [title "Dev Container"] #:duration [duration 5000])
  (if *notifications*
      (notify msg #:severity severity #:title title #:duration duration)
      (let ([line (string-append title ": " msg)])
        (cond
          [(equal? severity 'error) (set-error! line)]
          [(equal? severity 'warning) (set-warning! line)]
          [else (set-status! line)]))))

;; ---------------------------------------------------------------------------
;; Choice menu: a centred bordered list. j/k or arrows move, Enter picks,
;; 1-9 pick directly, Esc/q cancels. The callback gets the index or #f and
;; runs after the menu has closed.

(define MENU-NAME "devcontainer.hx-menu")

(struct Menu (title lines items selected callback))

(define (repeat-char c n)
  (if (<= n 0) "" (list->string (map (lambda (_) c) (range 0 n)))))

(define (max-length strings)
  (if (null? strings) 0 (apply max (map string-length strings))))

(define (menu-label i item)
  (string-append " " (number->string (+ i 1)) ". " item " "))

(define (render-menu state rect frame)
  (define items (Menu-items state))
  (define lines (Menu-lines state))
  (define labels (map (lambda (i) (menu-label i (list-ref items i))) (range 0 (length items))))
  (define inner-w (max 24 (max-length (append (list (Menu-title state)) lines labels))))
  (define w (min (area-width rect) (+ inner-w 4)))
  (define text-rows (if (null? lines) 0 (+ (length lines) 1)))
  (define h (min (area-height rect) (+ (length items) text-rows 2)))
  (define x (quotient (- (area-width rect) w) 2))
  (define y (max 0 (quotient (- (area-height rect) h) 2)))
  (define box-area (area x y w h))
  (define base (theme-scope-ref "ui.popup"))
  (define text (theme-scope-ref "ui.text"))
  (define selected-style (theme-scope-ref "ui.menu.selected"))
  (define dim (theme-scope-ref "ui.text.inactive"))
  (buffer/clear frame box-area)
  (block/render frame box-area (make-block base (theme-scope-ref "ui.window") "all" "rounded"))
  (frame-set-string! frame (+ x 2) y (string-append " " (Menu-title state) " ") text)
  (let loop ([ls lines] [row (+ y 1)])
    (when (not (null? ls))
      (frame-set-string! frame (+ x 2) row (car ls) dim)
      (loop (cdr ls) (+ row 1))))
  (define first-row (+ y 1 text-rows))
  (let loop ([i 0])
    (when (< i (length labels))
      (let* ([label (list-ref labels i)]
             [padded (string-append label (repeat-char #\space (- inner-w (string-length label))))]
             [style (if (= i (unbox (Menu-selected state))) selected-style text)])
        (frame-set-string! frame (+ x 2) (+ first-row i) padded style))
      (loop (+ i 1)))))

(define (finish state choice)
  (let ([cb (Menu-callback state)])
    (enqueue-thread-local-callback (lambda () (cb choice)))
    event-result/close))

(define (handle-menu state event)
  (define n (length (Menu-items state)))
  (define sel (Menu-selected state))
  (define ch (key-event-char event))
  (cond
    [(or (key-event-escape? event) (equal? ch #\q)) (finish state #f)]
    [(key-event-enter? event) (finish state (unbox sel))]
    [(or (key-event-down? event) (equal? ch #\j) (key-event-tab? event))
     (set-box! sel (modulo (+ (unbox sel) 1) n))
     event-result/consume]
    [(or (key-event-up? event) (equal? ch #\k))
     (set-box! sel (modulo (+ (unbox sel) (- n 1)) n))
     event-result/consume]
    [(let ([d (digit-index ch)]) (and d (< d n)))
     (finish state (digit-index ch))]
    ;; Swallow everything else while open: the menu is modal.
    [else event-result/consume]))

;; #\1..#\9 -> 0..8, anything else -> #f
(define (digit-index ch)
  (and (char? ch)
       (let ([d (string->number (list->string (list ch)))])
         (and (integer? d) (>= d 1) (<= d 9) (- d 1)))))

;;@doc
;; Show a modal menu. `lines` (optional) are explanatory lines under the title.
;; `callback` receives the chosen index, or #f when cancelled.
(define (dc-menu title items callback #:lines [lines '()])
  (push-component!
   (new-component! MENU-NAME
                   (Menu title lines items (box 0) callback)
                   render-menu
                   (hash "handle_event" handle-menu))))
