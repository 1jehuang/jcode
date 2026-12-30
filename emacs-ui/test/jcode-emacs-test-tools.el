;;; jcode-emacs-test-tools.el --- M2 tool/diff/cancel/soft-interrupt tests -*- lexical-binding: t; -*-

;;; Commentary:

;; M2 acceptance tests: interleaved tool cards isolated by call_id,
;; output-delta concat + tool_done remainder, truncation fold/expand,
;; unified diff faces, spinner/status transitions, cancel ending a turn
;; with success=false and a usable input area, soft interrupt pending
;; counts matched against session_status, and background progress tasks.

;;; Code:

(require 'ert)
(require 'cl-lib)
(require 'json)
(require 'jcode-emacs)
(require 'jcode-emacs-test-m1-helpers)

(defun jcode-emacs-test-tools--feed (ctx ev fields)
  "Feed one JSON event EV with FIELDS (alist) into CTX."
  (let* ((session (jcode-emacs-test--ctx-session ctx))
         (frame (append (list (cons 'v 1)
                              (cons 'ev ev)
                              (cons 'session_id (jcode-emacs--session-id session)))
                        fields)))
    (jcode-emacs-test--feed-text ctx (concat (json-encode frame) "\n"))))

(defun jcode-emacs-test-tools--flush (ctx)
  "Feed is queued; synchronously flush CTX's session."
  (jcode-emacs-session-flush (jcode-emacs-test--ctx-session ctx)))

(defun jcode-emacs-test-tools--text (ctx)
  "Return CTX's transcript buffer contents."
  (jcode-emacs-test--buffer-string (jcode-emacs-test--ctx-session ctx)))

(defun jcode-emacs-test-tools--card (ctx call-id)
  "Return CTX's tool card record for CALL-ID."
  (gethash call-id (jcode-emacs--session-tools
                    (jcode-emacs-test--ctx-session ctx))))

(defun jcode-emacs-test-tools--substring-between (haystack start-needle end-needle)
  "Return HAYSTACK from START-NEEDLE up to (not including) END-NEEDLE."
  (let ((s (string-match (regexp-quote start-needle) haystack)))
    (should s)
    (let* ((start (match-beginning 0))
           (e (string-match (regexp-quote end-needle) haystack (match-end 0))))
      (substring haystack start (or e (length haystack))))))

(defun jcode-emacs-test-tools--face-at (ctx needle)
  "Return the `face' property at the first occurrence of NEEDLE in CTX."
  (with-current-buffer (jcode-emacs--session-buffer
                        (jcode-emacs-test--ctx-session ctx))
    (goto-char (point-min))
    (should (search-forward needle nil t))
    (get-text-property (match-beginning 0) 'face)))

(defun jcode-emacs-test-tools--folded-overlays (ctx)
  "Return all fold overlays in CTX's transcript buffer."
  (with-current-buffer (jcode-emacs--session-buffer
                        (jcode-emacs-test--ctx-session ctx))
    (let (result)
      (dolist (ov (overlays-in (point-min) (point-max)))
        (when (overlay-get ov 'jcode-emacs-fold)
          (push ov result)))
      result)))

(ert-deftest jcode-emacs-test-tools-parallel-interleaved-cards ()
  "Interleaved tool events produce two cards with no crosstalk."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-tools")))
    (unwind-protect
        (let ((session (jcode-emacs-test--ctx-session ctx)))
          (jcode-emacs-test-tools--feed
           ctx "tool_start" '((call_id . "c1") (name . "read")))
          (jcode-emacs-test-tools--feed
           ctx "tool_start" '((call_id . "c2") (name . "bash")))
          (jcode-emacs-test-tools--feed
           ctx "tool_input_delta" '((call_id . "c1") (delta . "{\"path\":")))
          (jcode-emacs-test-tools--feed
           ctx "tool_input_delta" '((call_id . "c2") (delta . "{\"cmd\":\"ls\"}")))
          (jcode-emacs-test-tools--feed
           ctx "tool_input_delta" '((call_id . "c1") (delta . "\"x\"}")))
          (jcode-emacs-test-tools--feed
           ctx "tool_exec" '((call_id . "c1") (name . "read")))
          (jcode-emacs-test-tools--feed
           ctx "tool_exec" '((call_id . "c2") (name . "bash")))
          (jcode-emacs-test-tools--feed
           ctx "tool_output_delta" '((call_id . "c1") (delta . "AAA")))
          (jcode-emacs-test-tools--feed
           ctx "tool_output_delta" '((call_id . "c2") (delta . "BBB")))
          (jcode-emacs-test-tools--feed
           ctx "tool_output_delta" '((call_id . "c1") (delta . "CCC")))
          (jcode-emacs-test-tools--feed
           ctx "tool_done" '((call_id . "c1") (name . "read") (output . "DDD")))
          (jcode-emacs-test-tools--feed
           ctx "tool_done" '((call_id . "c2") (name . "bash") (output . "EEE")))
          (jcode-emacs-test-tools--flush ctx)
          (let* ((text (jcode-emacs-test-tools--text ctx))
                 (card1 (jcode-emacs-test-tools--substring-between
                         text "[tool read" "[tool bash"))
                 (card2 (jcode-emacs-test-tools--substring-between
                         text "[tool bash" "\n\n")))
            ;; Two distinct cards, in start order.
            (should (< (string-match-p "\\[tool read" text)
                       (string-match-p "\\[tool bash" text)))
            ;; Card 1 own args/output, no crosstalk.
            (should (string-match-p "\\[tool read [^]]*\\]" card1))
            (should (string-match-p "✓ done" card1))
            (should (string-match-p (regexp-quote "{\"path\":\"x\"}") card1))
            (should (string-match-p (regexp-quote "│ AAACCCDDD") card1))
            (should-not (string-match-p "input:" card1))
            (should-not (string-match-p "output:" card1))
            (should-not (string-match-p (regexp-quote "{\"cmd\":\"ls\"}") card1))
            (should-not (string-match-p "BBB" card1))
            ;; Card 2 own args/output, no crosstalk.
            (should (string-match-p "\\[tool bash [^]]*\\]" card2))
            (should (string-match-p "✓ done" card2))
            (should (string-match-p (regexp-quote "{\"cmd\":\"ls\"}") card2))
            (should (string-match-p (regexp-quote "│ BBBEEE") card2))
            (should-not (string-match-p "input:" card2))
            (should-not (string-match-p "output:" card2))
            (should-not (string-match-p (regexp-quote "{\"path\":\"x\"}") card2))
            (should-not (string-match-p "AAA" card2)))
          ;; Cards isolated in the session registry too.
          (should (equal (jcode-emacs--tool-card-output-full
                          (jcode-emacs-test-tools--card ctx "c1"))
                         "AAACCCDDD"))
          (should (equal (jcode-emacs--tool-card-output-full
                          (jcode-emacs-test-tools--card ctx "c2"))
                         "BBBEEE"))
          (should (jcode-emacs--session-tools session)))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-tools-input-delta-empty-call-id-fallback ()
  "An empty tool_input_delta call_id targets the last started card."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-tools")))
    (unwind-protect
        (progn
          (jcode-emacs-test-tools--feed
           ctx "tool_start" '((call_id . "c1") (name . "read")))
          (jcode-emacs-test-tools--feed
           ctx "tool_input_delta" '((call_id . "") (delta . "{\"a\":1}")))
          (jcode-emacs-test-tools--flush ctx)
          (let ((text (jcode-emacs-test-tools--text ctx)))
            (should (string-match-p (regexp-quote "{\"a\":1}") text))
            (should-not (string-match-p "input:" text))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-tools-spinner-and-error-status ()
  "Running headers carry a spinner; done becomes ok or error."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-tools")))
    (unwind-protect
        (progn
          (jcode-emacs-test-tools--feed
           ctx "tool_start" '((call_id . "c1") (name . "read")))
          (jcode-emacs-test-tools--feed
           ctx "tool_exec" '((call_id . "c1") (name . "read")))
          (jcode-emacs-test-tools--flush ctx)
          (let ((text (jcode-emacs-test-tools--text ctx)))
            (should (string-match-p "running" text))
            (should (string-match-p "●" text)))
          ;; The spinner timer runs while a card is active.
          (let ((session (jcode-emacs-test--ctx-session ctx)))
            (should (jcode-emacs--session-tool-spinner-timer session))
            ;; The tick keeps running-card state fresh without a second glyph.
            (jcode-emacs-tools--spinner-tick session)
            (should (string-match-p "●"
                                    (jcode-emacs-test-tools--text ctx))))
          (jcode-emacs-test-tools--feed
           ctx "tool_output_delta" '((call_id . "c1") (delta . "ok")))
          (jcode-emacs-test-tools--flush ctx)
          (should (string-match-p "running" (jcode-emacs-test-tools--text ctx)))
          (jcode-emacs-test-tools--feed
           ctx "tool_done" '((call_id . "c1") (name . "read") (output . "")))
          (jcode-emacs-test-tools--flush ctx)
          (let ((text (jcode-emacs-test-tools--text ctx)))
            (should (string-match-p "✓ done" text))
            (should-not (string-match-p "running" text)))
          (should-not (jcode-emacs--session-tool-spinner-timer
                       (jcode-emacs-test--ctx-session ctx)))
          ;; Error status renders an error marker and message.
          (jcode-emacs-test-tools--feed
           ctx "tool_start" '((call_id . "c2") (name . "bash")))
          (jcode-emacs-test-tools--feed
           ctx "tool_done" '((call_id . "c2") (name . "bash")
                             (output . "") (error . "boom")))
          (jcode-emacs-test-tools--flush ctx)
          (let ((text (jcode-emacs-test-tools--text ctx)))
            (should (string-match-p "✗ error" text))
            (should (string-match-p "error: boom" text))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-tools-output-truncation-fold-expand ()
  "Oversized tool output folds past the limit and TAB expands it."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-tools"))
        (jcode-emacs-tool-output-limit 20))
    (unwind-protect
        (let* ((payload (mapconcat (lambda (i) (format "%02d" i))
                                   (number-sequence 0 49) ""))
               (session (jcode-emacs-test--ctx-session ctx)))
          (should (= (length payload) 100))
          (jcode-emacs-test-tools--feed
           ctx "tool_start" '((call_id . "c1") (name . "bash")))
          (jcode-emacs-test-tools--feed
           ctx "tool_output_delta" (list (cons 'call_id "c1")
                                         (cons 'delta payload)))
          (jcode-emacs-test-tools--feed
           ctx "tool_done" '((call_id . "c1") (name . "bash") (output . "")))
          (jcode-emacs-test-tools--flush ctx)
          (let* ((card (jcode-emacs-test-tools--card ctx "c1"))
                 (text (jcode-emacs-test-tools--text ctx))
                 (overlays (jcode-emacs-test-tools--folded-overlays ctx)))
            (should (equal (jcode-emacs--tool-card-output-full card) payload))
            (should (jcode-emacs--tool-card-output-folded card))
            ;; Indicator mentions hidden bytes; visible prefix is present.
            (should (string-match-p "output truncated" text))
            (should (string-match-p "80 bytes hidden" text))
            (should (string-match-p (regexp-quote (substring payload 0 20)) text))
            (should (>= (length overlays) 1))
            (let ((ov (cl-find-if
                       (lambda (candidate)
                         (with-current-buffer (jcode-emacs--session-buffer session)
                           (string-prefix-p
                            "│ "
                            (buffer-substring-no-properties
                             (overlay-start candidate)
                             (overlay-end candidate)))))
                       overlays)))
              (should ov)
              (let ((hidden (with-current-buffer
                                 (jcode-emacs--session-buffer session)
                               (buffer-substring-no-properties
                                (overlay-start ov) (overlay-end ov)))))
                (should (eq (overlay-get ov 'invisible) t))
                (should (equal (replace-regexp-in-string "^│ " "" hidden)
                               (substring payload 20)))
                ;; Toggle at the indicator line expands, toggling again folds.
                (with-current-buffer (jcode-emacs--session-buffer session)
                  (goto-char (point-min))
                  (should (search-forward "output truncated" nil t))
                  (should-not (jcode-emacs-render-toggle-fold-at-point))
                  (should (eq (overlay-get ov 'invisible) nil))
                  (should (jcode-emacs-render-toggle-fold-at-point))
                  (should (eq (overlay-get ov 'invisible) t)))))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-tools-diff-output-faces ()
  "Unified diff tool output gets diff-mode faces."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-tools")))
    (unwind-protect
        (progn
          (jcode-emacs-test-tools--feed
           ctx "tool_start" '((call_id . "c1") (name . "bash")))
          (jcode-emacs-test-tools--feed
           ctx "tool_done"
           '((call_id . "c1") (name . "bash")
             (output . "--- a/f\n+++ b/f\n@@ -1 +1 @@\n-old\n+new\n")))
          (jcode-emacs-test-tools--flush ctx)
          (should (eq (jcode-emacs-test-tools--face-at ctx "-old")
                      'diff-removed))
          (should (eq (jcode-emacs-test-tools--face-at ctx "+new")
                      'diff-added))
          (should (eq (jcode-emacs-test-tools--face-at ctx "@@ -1 +1 @@")
                      'diff-hunk-header))
          (should (eq (jcode-emacs-test-tools--face-at ctx "--- a/f")
                      'diff-file-header))
          (should (eq (jcode-emacs-test-tools--face-at ctx "+++ b/f")
                      'diff-file-header))
          ;; In a fresh `emacs -Q' session, jcode-emacs-tools requires
          ;; diff-mode so every face used below is really defined.
          (dolist (face '(diff-file-header diff-hunk-header
                                          diff-added diff-removed))
            (should (facep face)))
          (let ((face (jcode-emacs-test-tools--face-at ctx "+new")))
            (should (eq face 'diff-added))
            ;; Resolving an attribute signals "Invalid face" when undefined.
            (should (face-attribute face :foreground))
            (should (face-attribute face :background))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-tools-cancel-ends-turn-and-restores-input ()
  "cancel sends the request; failed turn_done clears input for reuse."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-cancel")))
    (unwind-protect
        (let* ((session (jcode-emacs-test--ctx-session ctx))
               (input (jcode-emacs--session-input-buffer session)))
          (jcode-emacs-test-tools--feed
           ctx "text_delta" '((text . "working") (message_id . "m1")))
          (jcode-emacs-test-tools--flush ctx)
          (should (jcode-emacs-session-turn-active-p session))
          (should (string-match-p "working" (jcode-emacs-test-tools--text ctx)))
          (should (string-match-p "turn active"
                                  (jcode-emacs-input-status-line session)))
          ;; Cancel request goes out on the live connection.
          (jcode-emacs-cancel session)
          (let* ((frames (jcode-emacs-test--sent-frames-ctx ctx))
                 (cancel (cl-find-if
                          (lambda (f) (equal (gethash "req" f) "cancel"))
                          frames)))
            (should cancel)
            (should (equal (gethash "session_id" cancel) "s-cancel")))
          ;; Server ends the turn with success=false; assistant text discarded.
          (jcode-emacs-test-tools--feed
           ctx "turn_stopped" '((reason . "cancelled") (message . "stopped by user")))
          (jcode-emacs-test-tools--feed
           ctx "turn_done" '((success . :json-false) (stop_reason . "cancelled")))
          (jcode-emacs-test-tools--flush ctx)
          (should-not (jcode-emacs-session-turn-active-p session))
          (should-not (string-match-p "working" (jcode-emacs-test-tools--text ctx)))
          (should (equal (plist-get (jcode-emacs--session-turn session) :success)
                         nil))
          (should (string-match-p "\\[ready\\]"
                                  (jcode-emacs-input-status-line session)))
          ;; Input area is usable again: send a new message.
          (with-current-buffer input
            (should-not buffer-read-only)
            (let ((inhibit-read-only t))
              (erase-buffer)
              (insert "after cancel"))
            (jcode-emacs-input-send))
          (let ((send (cl-find-if
                       (lambda (f) (equal (gethash "req" f) "send_message"))
                       (jcode-emacs-test--sent-frames-ctx ctx))))
            (should send)
            (should (equal (gethash "content" send) "after cancel"))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-tools-soft-interrupt-pending-and-settlement ()
  "Soft interrupts track client_id previews and match session_status."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-soft")))
    (unwind-protect
        (let* ((session (jcode-emacs-test--ctx-session ctx))
               (id1 (jcode-emacs-session-soft-interrupt session "steer 1"))
               (id2 (jcode-emacs-session-soft-interrupt session "steer 2")))
          ;; Requests carry session_id/content/client_id; ids are distinct.
          (let ((frames (cl-remove-if-not
                         (lambda (f)
                           (equal (gethash "req" f) "soft_interrupt"))
                         (jcode-emacs-test--sent-frames-ctx ctx))))
            (should (= (length frames) 2))
            (should (equal (append (mapcar (lambda (f) (gethash "session_id" f))
                                           frames) nil)
                           '("s-soft" "s-soft")))
            (should (equal (append (mapcar (lambda (f) (gethash "content" f))
                                           frames) nil)
                           '("steer 1" "steer 2")))
            (should (stringp (gethash "client_id" (car frames))))
            (should-not (equal id1 id2)))
          ;; Two queued previews, count 2, status line shows pending 2.
          (should (= (length (jcode-emacs--session-soft-interrupts session)) 2))
          (should (= (jcode-emacs--session-pending-soft-interrupts session) 2))
          (should (string-match-p "\\[pending 2\\]"
                                  (jcode-emacs-input-status-line session)))
          (should (eq (jcode-emacs-test-tools--face-at ctx "› steer 1")
                      'jcode-emacs-queued-face))
          ;; session_status snapshot agrees with local pending count.
          (jcode-emacs-test-tools--feed
           ctx "session_status"
           '((status . "running") (pending_soft_interrupts . 2)))
          (jcode-emacs-test-tools--flush ctx)
          (should (= (jcode-emacs--session-pending-soft-interrupts session) 2))
          ;; Injecting the first client id settles only that preview.
          (jcode-emacs-test-tools--feed
           ctx "soft_interrupt_injected"
           (list (cons 'client_ids (vector id1)) (cons 'content "steer 1")))
          (jcode-emacs-test-tools--flush ctx)
          (should (= (length (jcode-emacs--session-soft-interrupts session)) 1))
          (should (= (jcode-emacs--session-pending-soft-interrupts session) 1))
          (should (string-match-p "\\[pending 1\\]"
                                  (jcode-emacs-input-status-line session)))
          (should (eq (jcode-emacs-test-tools--face-at ctx "› steer 1")
                      'jcode-emacs-user-face))
          (should (eq (jcode-emacs-test-tools--face-at ctx "› steer 2")
                      'jcode-emacs-queued-face))
          (jcode-emacs-test-tools--feed
           ctx "session_status"
           '((status . "running") (pending_soft_interrupts . 1)))
          (jcode-emacs-test-tools--flush ctx)
          (should (= (jcode-emacs--session-pending-soft-interrupts session) 1))
          ;; Cancelling the second id sends a real request and its
          ;; soft_interrupts_cancelled reply (reply_to, no session_id)
          ;; retracts the preview and clears the count.
          (let ((targets (jcode-emacs-session-cancel-soft-interrupts
                          session (list id2))))
            (should (equal targets (list id2))))
          (let* ((frames (jcode-emacs-test--sent-frames-ctx ctx))
                 (req (cl-find-if
                       (lambda (f)
                         (equal (gethash "req" f) "cancel_soft_interrupts"))
                       frames)))
            (should req)
            (should (equal (gethash "session_id" req) "s-soft"))
            (should (equal (append (gethash "client_ids" req) nil)
                           (list id2)))
            (let ((reply (make-hash-table :test 'equal)))
              (puthash "v" 1 reply)
              (puthash "reply_to" (gethash "id" req) reply)
              (puthash "ev" "soft_interrupts_cancelled" reply)
              (puthash "cancelled" (vector id2) reply)
              (puthash "not_queued" [] reply)
              (should (eq (jcode-emacs-protocol-dispatch
                           (jcode-emacs-test--ctx-conn ctx) reply)
                          'reply))))
          (should-not (jcode-emacs--session-soft-interrupts session))
          (should (= (jcode-emacs--session-pending-soft-interrupts session) 0))
          (should-not (string-match-p "steer 2"
                                      (jcode-emacs-test-tools--text ctx)))
          (should (string-match-p "steer 1"
                                  (jcode-emacs-test-tools--text ctx)))
          (should (string-match-p "\\[ready\\]"
                                  (jcode-emacs-input-status-line session)))
          (should-not (string-match-p "pending"
                                      (jcode-emacs-input-status-line session))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-tools-turn-done-pending-soft-interrupts ()
  "turn_done.pending_soft_interrupts updates the pending count and mode-line."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-soft-done")))
    (unwind-protect
        (let ((session (jcode-emacs-test--ctx-session ctx)))
          (jcode-emacs-session-soft-interrupt session "steer 1")
          (jcode-emacs-session-soft-interrupt session "steer 2")
          (jcode-emacs-test-tools--feed
           ctx "turn_done"
           '((success . t) (pending_soft_interrupts . 1)))
          (jcode-emacs-test-tools--flush ctx)
          (should (= (jcode-emacs--session-pending-soft-interrupts session) 1))
          (should (string-match-p "\\[pending 1\\]"
                                  (jcode-emacs-input-status-line session)))
          ;; Zero clears the pending indicator even without session_status.
          (jcode-emacs-test-tools--feed
           ctx "turn_done"
           '((success . t) (pending_soft_interrupts . 0)))
          (jcode-emacs-test-tools--flush ctx)
          (should (= (jcode-emacs--session-pending-soft-interrupts session) 0))
          (should-not (string-match-p "pending"
                                      (jcode-emacs-input-status-line session))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-tools-background-progress-tasks ()
  "background_progress updates header-line/*jcode-tasks* and retires on done."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-bg")))
    (unwind-protect
        (let ((session (jcode-emacs-test--ctx-session ctx)))
          (jcode-emacs-test-tools--feed
           ctx "background_progress"
           '((task_id . "t1") (label . "bash") (percent . 42)
             (summary . "42% · Running tests")))
          (jcode-emacs-test-tools--flush ctx)
          (let ((tasks (with-current-buffer (get-buffer "*jcode-tasks*")
                         (buffer-string))))
            (should (string-match-p "bash" tasks))
            (should (string-match-p "Running tests" tasks)))
          (should (string-match-p "Running tests"
                                  (jcode-emacs-session-header-line session)))
          (should (jcode-emacs-tools-background-summary session))
          ;; Task completion retires it from both the buffer and header-line.
          (jcode-emacs-test-tools--feed
           ctx "background_progress"
           '((task_id . "t1") (label . "bash") (percent . 100)
             (summary . "42% · Running tests") (done . t)))
          (jcode-emacs-test-tools--flush ctx)
          (let ((tasks (with-current-buffer (get-buffer "*jcode-tasks*")
                         (buffer-string))))
            (should-not (string-match-p "bash" tasks))
            (should-not (string-match-p "Running tests" tasks)))
          (should-not (string-match-p "Running tests"
                                      (jcode-emacs-session-header-line session)))
          (should-not (jcode-emacs-tools-background-summary session)))
      (when (get-buffer "*jcode-tasks*")
        (kill-buffer "*jcode-tasks*"))
      (jcode-emacs-test--cleanup ctx))))

(provide 'jcode-emacs-test-tools)

;;; jcode-emacs-test-tools.el ends here
