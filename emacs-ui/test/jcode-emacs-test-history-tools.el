;;; jcode-emacs-test-history-tools.el --- history tool cards ERT tests -*- lexical-binding: t; -*-

;;; Commentary:

;; Coverage for #23: history `role="tool"' rows use the same foldable
;; tool cards as runtime events, default folded, with no literal
;; `input:'/'output:' labels anywhere.

;;; Code:

(require 'ert)
(require 'cl-lib)
(require 'jcode-emacs)
(require 'jcode-emacs-test-m1-helpers)

(defun jcode-emacs-test-history-tools--msg (role content &optional tool)
  "Build a history message hash-table for ROLE, CONTENT and TOOL."
  (let ((msg (make-hash-table :test 'equal)))
    (puthash "role" role msg)
    (puthash "content" content msg)
    (when tool (puthash "tool" tool msg))
    msg))

(defun jcode-emacs-test-history-tools--tool (name &optional id input)
  "Build a history tool metadata hash-table for NAME, ID and INPUT."
  (let ((tool (make-hash-table :test 'equal)))
    (puthash "name" name tool)
    (when id (puthash "id" id tool))
    (when input (puthash "input" input tool))
    tool))

(defun jcode-emacs-test-history-tools--frame (ev fields)
  "Build a runtime event frame hash-table for EV and alist FIELDS."
  (let ((frame (make-hash-table :test 'equal)))
    (puthash "v" 1 frame)
    (puthash "ev" ev frame)
    (dolist (field fields)
      (puthash (car field) (cdr field) frame))
    frame))

(defun jcode-emacs-test-history-tools--buffer-text (session)
  "Return SESSION's transcript without text properties."
  (with-current-buffer (jcode-emacs--session-buffer session)
    (buffer-substring-no-properties (point-min) (point-max))))

(defun jcode-emacs-test-history-tools--fold-overlays (session)
  "Return all fold overlays in SESSION's transcript."
  (with-current-buffer (jcode-emacs--session-buffer session)
    (cl-remove-if-not (lambda (ov) (overlay-get ov 'jcode-emacs-fold))
                      (overlays-in (point-min) (point-max)))))

(defun jcode-emacs-test-history-tools--visible-text (session)
  "Return text visible under active `invisible' overlays in SESSION."
  (with-current-buffer (jcode-emacs--session-buffer session)
    (let ((pos (point-min))
          chars)
      (while (< pos (point-max))
        (unless (cl-some (lambda (ov) (overlay-get ov 'invisible))
                         (overlays-at pos))
          (push (char-after pos) chars))
        (setq pos (1+ pos)))
      (concat (nreverse chars)))))

(defun jcode-emacs-test-history-tools--card (session call-id)
  "Return SESSION's tool card for CALL-ID."
  (gethash call-id (jcode-emacs--session-tools session)))

(ert-deftest jcode-emacs-test-history-tools-folded-card-and-toggle ()
  "History tool rows render as default-folded cards with visible toggling."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-ht-fold"))
         (session (jcode-emacs-test--ctx-session ctx))
         (messages
          (list
           (jcode-emacs-test-history-tools--msg
            "tool" "alpha\nbeta\ngamma\n"
            (jcode-emacs-test-history-tools--tool "read" "h1")))))
    (unwind-protect
        (progn
          (jcode-emacs-render-history session messages)
          (let* ((card (jcode-emacs-test-history-tools--card session "h1"))
                 (overlays (jcode-emacs-test-history-tools--fold-overlays session))
                 (collapsed (jcode-emacs-test-history-tools--visible-text session)))
            (should card)
            (should (= (length overlays) 1))
            (should (eq (overlay-get (car overlays) 'invisible) t))
            (should-not (string-match-p "alpha" collapsed))
            (should-not (string-match-p "beta" collapsed))
            ;; TAB on the history card header expands the body.
            (with-current-buffer (jcode-emacs--session-buffer session)
              (goto-char (point-min))
              (should (search-forward "[tool read" nil t))
              (jcode-emacs-render-toggle-fold-at-point))
            (should-not (overlay-get (car overlays) 'invisible))
            (let ((expanded (jcode-emacs-test-history-tools--visible-text session)))
              (should (string-match-p (regexp-quote "│ alpha") expanded))
              (should (string-match-p "beta" expanded))
              (should-not (equal collapsed expanded)))
            ;; Toggling the same card folds it again.
            (with-current-buffer (jcode-emacs--session-buffer session)
              (goto-char (point-min))
              (should (search-forward "[tool read" nil t))
              (jcode-emacs-render-toggle-fold-at-point))
            (should (eq (overlay-get (car overlays) 'invisible) t))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-history-tools-no-literal-input-output-labels ()
  "History and folded runtime cards contain no literal input:/output:."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-ht-labels")))
    (unwind-protect
        (let ((session (jcode-emacs-test--ctx-session ctx)))
          ;; History card.
          (jcode-emacs-render-history
           session
           (list
            (jcode-emacs-test-history-tools--msg
             "tool" "history line one\nhistory line two\n"
             (jcode-emacs-test-history-tools--tool "read" "hl" "{\"path\":\"x\"}"))))
          (let ((history-text
                 (jcode-emacs-test-history-tools--buffer-text session)))
            (should-not (string-match-p "input:" history-text))
            (should-not (string-match-p "output:" history-text))
            (should (string-match-p (regexp-quote "│ history line one")
                                    history-text)))
          ;; Runtime folded card.
          (jcode-emacs-render-history session nil)
          (jcode-emacs-tools-handle-start
           session
           (jcode-emacs-test-history-tools--frame
            "tool_start" '(("call_id" . "r1") ("name" . "bash"))))
          (jcode-emacs-tools-handle-input-delta
           session
           (jcode-emacs-test-history-tools--frame
            "tool_input_delta"
            '(("call_id" . "r1") ("delta" . "{\"cmd\":\"ls\"}"))))
          (jcode-emacs-tools-handle-output-delta
           session
           (jcode-emacs-test-history-tools--frame
            "tool_output_delta"
            '(("call_id" . "r1") ("delta" . "runtime line\n"))))
          (jcode-emacs-tools-handle-done
           session
           (jcode-emacs-test-history-tools--frame
            "tool_done"
            '(("call_id" . "r1") ("name" . "bash") ("output" . ""))))
          (let ((runtime-text
                 (jcode-emacs-test-history-tools--buffer-text session)))
            (should-not (string-match-p "input:" runtime-text))
            (should-not (string-match-p "output:" runtime-text))
            (should (string-match-p "✓ done" runtime-text))
            (should (string-match-p (regexp-quote "{\"cmd\":\"ls\"}")
                                    runtime-text))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-history-tools-registry-and-set-all-folds ()
  "History card ids are registered and C-c j E/X cover history + runtime."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-ht-folds")))
    (unwind-protect
        (let ((session (jcode-emacs-test--ctx-session ctx)))
          (jcode-emacs-render-history
           session
           (list
            (jcode-emacs-test-history-tools--msg
             "tool" "history body\n"
             (jcode-emacs-test-history-tools--tool "read" "h1"))))
          (jcode-emacs-tools-handle-start
           session
           (jcode-emacs-test-history-tools--frame
            "tool_start" '(("call_id" . "r1") ("name" . "bash"))))
          (jcode-emacs-tools-handle-done
           session
           (jcode-emacs-test-history-tools--frame
            "tool_done"
            '(("call_id" . "r1") ("name" . "bash")
              ("output" . "runtime body\n"))))
          (let* ((tools (jcode-emacs--session-tools session))
                 (hcard (gethash "h1" tools))
                 (rcard (gethash "r1" tools)))
            (should hcard)
            (should rcard)
            (should (jcode-emacs-tools--card-overlays hcard))
            (should (jcode-emacs-tools--card-overlays rcard))
            (should (>= (jcode-emacs-render-set-all-folds session nil) 2))
            (dolist (card (list hcard rcard))
              (dolist (ov (jcode-emacs-tools--card-overlays card))
                (should-not (overlay-get ov 'invisible))))
            (should (>= (jcode-emacs-render-set-all-folds session t) 2))
            (dolist (card (list hcard rcard))
              (dolist (ov (jcode-emacs-tools--card-overlays card))
                (should (overlay-get ov 'invisible))))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-history-tools-replay-idempotent ()
  "Replaying the same history replaces cards and keeps fold state stable."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-ht-replay"))
         (session (jcode-emacs-test--ctx-session ctx))
         (messages
          (list
           (jcode-emacs-test-history-tools--msg
            "user" "hi")
           (jcode-emacs-test-history-tools--msg
            "tool" "one\ntwo\n"
            (jcode-emacs-test-history-tools--tool "read" "dup")))))
    (unwind-protect
        (progn
          (jcode-emacs-render-history session messages)
          (let ((first (jcode-emacs-test-history-tools--buffer-text session))
                (first-overlays
                 (length (jcode-emacs-test-history-tools--fold-overlays session))))
            (jcode-emacs-render-history session messages)
            (let ((second (jcode-emacs-test-history-tools--buffer-text session))
                  (second-overlays
                   (length (jcode-emacs-test-history-tools--fold-overlays session)))
                  (card (jcode-emacs-test-history-tools--card session "dup")))
              (should (equal first second))
              (should (= first-overlays second-overlays))
              (should (= (hash-table-count
                          (jcode-emacs--session-tools session))
                         1))
              (should card)
              (should (= (length (jcode-emacs-test-history-tools--fold-overlays
                                  session))
                         1))
              (should (eq (jcode-emacs--tool-card-status card) 'done))
              (dolist (ov (jcode-emacs-test-history-tools--fold-overlays session))
                (should (eq (overlay-get ov 'invisible) t))))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-history-tools-header-fallback-and-empty ()
  "History header shows name/✓, fallback ids are stable, empty has no body."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-ht-header")))
    (unwind-protect
        (let* ((session (jcode-emacs-test--ctx-session ctx))
               (messages
                (list
                 (jcode-emacs-test-history-tools--msg
                  "tool" "data line\n"
                  (jcode-emacs-test-history-tools--tool "read"))
                 (jcode-emacs-test-history-tools--msg
                  "tool" ""
                  (jcode-emacs-test-history-tools--tool "noop")))))
          (jcode-emacs-render-history session messages)
          (let ((text (jcode-emacs-test-history-tools--buffer-text session)))
            (should (string-match-p "\\[tool read ✓ done" text))
            (should (string-match-p "\\[tool noop ✓ done" text)))
          (should (jcode-emacs-test-history-tools--card session "history-0"))
          (should (jcode-emacs-test-history-tools--card session "history-1"))
          (should (jcode-emacs-tools--card-overlays
                   (jcode-emacs-test-history-tools--card session "history-0")))
          (should (eq (jcode-emacs--tool-card-status
                       (jcode-emacs-test-history-tools--card
                        session "history-1"))
                      'done))
          (should-not (jcode-emacs-tools--card-overlays
                       (jcode-emacs-test-history-tools--card
                        session "history-1")))
          ;; Expand first card: body is rendered with the │ prefix.
          (with-current-buffer (jcode-emacs--session-buffer session)
            (goto-char (point-min))
            (should (search-forward "[tool read" nil t))
            (jcode-emacs-render-toggle-fold-at-point))
          (let ((expanded (jcode-emacs-test-history-tools--visible-text session)))
            (should (string-match-p (regexp-quote "│ data line") expanded))))
      (jcode-emacs-test--cleanup ctx))))

(provide 'jcode-emacs-test-history-tools)

;;; jcode-emacs-test-history-tools.el ends here
