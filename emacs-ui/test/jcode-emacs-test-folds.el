;;; jcode-emacs-test-folds.el --- fold and status-color ERT tests -*- lexical-binding: t; -*-

;;; Commentary:

;; Coverage for #16: tool output folds after `tool_done', reasoning
;; headers report fold state and line count, expand/collapse-all commands
;; and keybindings, and error/warning/success semantic faces.

;;; Code:

(require 'ert)
(require 'cl-lib)
(require 'json)
(require 'jcode-emacs)
(require 'jcode-emacs-test-m1-helpers)

(defun jcode-emacs-test-folds--feed (ctx ev fields)
  "Feed JSON event EV with FIELDS into CTX and flush it."
  (let* ((session (jcode-emacs-test--ctx-session ctx))
         (frame (append (list (cons 'v 1)
                              (cons 'ev ev)
                              (cons 'session_id (jcode-emacs--session-id session)))
                        fields)))
    (jcode-emacs-test--feed-text ctx (concat (json-encode frame) "\n"))
    (jcode-emacs-session-flush session)))

(defun jcode-emacs-test-folds--text (ctx)
  "Return CTX's transcript text."
  (jcode-emacs-test--buffer-string (jcode-emacs-test--ctx-session ctx)))

(defun jcode-emacs-test-folds--overlays (session)
  "Return all fold overlays in SESSION's transcript."
  (with-current-buffer (jcode-emacs--session-buffer session)
    (cl-remove-if-not (lambda (ov) (overlay-get ov 'jcode-emacs-fold))
                      (overlays-in (point-min) (point-max)))))

(defun jcode-emacs-test-folds--face-at (session needle)
  "Return the face at the first NEEDLE in SESSION's transcript."
  (with-current-buffer (jcode-emacs--session-buffer session)
    (goto-char (point-min))
    (should (search-forward needle nil t))
    (get-text-property (match-beginning 0) 'face)))

(defun jcode-emacs-test-folds--tool-card (ctx call-id)
  "Return CTX's tool card for CALL-ID."
  (gethash call-id (jcode-emacs--session-tools
                    (jcode-emacs-test--ctx-session ctx))))

(ert-deftest jcode-emacs-test-folds-tool-done-default-and-header-toggle ()
  "A completed tool card is folded with line/byte stats; TAB toggles it."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-fold-tool")))
    (unwind-protect
        (let ((session (jcode-emacs-test--ctx-session ctx)))
          (jcode-emacs-test-folds--feed
           ctx "tool_start" '((call_id . "c1") (name . "bash")))
          (jcode-emacs-test-folds--feed
           ctx "tool_output_delta" '((call_id . "c1")
                                     (delta . "one\ntwo\nthree\n")))
          (jcode-emacs-test-folds--feed
           ctx "tool_done" '((call_id . "c1") (name . "bash") (output . "")))
          (let* ((card (jcode-emacs-test-folds--tool-card ctx "c1"))
                 (overlay (jcode-emacs--tool-card-output-fold-overlay card))
                 (text (jcode-emacs-test-folds--text ctx)))
            (should (jcode-emacs--tool-card-output-done card))
            (should (jcode-emacs--tool-card-output-folded card))
            (should overlay)
            (should (eq (overlay-get overlay 'invisible) t))
            (should (string-match-p "3 行" text))
            (should (string-match-p "14 B" text))
            ;; TAB on the header expands, then folds again.
            (with-current-buffer (jcode-emacs--session-buffer session)
              (goto-char (point-min))
              (should (search-forward "✓ done" nil t))
              (jcode-emacs-chat-toggle-fold)
              (should-not (overlay-get overlay 'invisible))
              (should (jcode-emacs--tool-card-output-user-expanded card))
              (jcode-emacs-chat-toggle-fold)
              (should (overlay-get overlay 'invisible))
              (should-not (jcode-emacs--tool-card-output-user-expanded card)))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-folds-running-visible-and-manual-expanded ()
  "Running output stays unfolded and a manually expanded card stays open."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-fold-running")))
    (unwind-protect
        (let ((session (jcode-emacs-test--ctx-session ctx)))
          (jcode-emacs-test-folds--feed
           ctx "tool_start" '((call_id . "c1") (name . "bash")))
          (jcode-emacs-test-folds--feed
           ctx "tool_output_delta" '((call_id . "c1") (delta . "progress\n")))
          (let ((card (jcode-emacs-test-folds--tool-card ctx "c1")))
            (should (eq (jcode-emacs--tool-card-status card) 'running))
            (should-not (jcode-emacs--tool-card-output-fold-overlay card))
            (should (string-match-p "progress" (jcode-emacs-test-folds--text ctx))))
          (jcode-emacs-test-folds--feed
           ctx "tool_done" '((call_id . "c1") (name . "bash")
                             (output . "a\nb\n")))
          (let* ((card (jcode-emacs-test-folds--tool-card ctx "c1"))
                 (overlay (jcode-emacs--tool-card-output-fold-overlay card)))
            (should overlay)
            (should (eq (overlay-get overlay 'invisible) t))
            ;; Expand from the body text, then append more output.
            (with-current-buffer (jcode-emacs--session-buffer session)
              (goto-char (point-min))
              (should (search-forward "│ a" nil t))
              (jcode-emacs-chat-toggle-fold))
            (should-not (overlay-get overlay 'invisible))
            (jcode-emacs-test-folds--feed
             ctx "tool_output_delta" '((call_id . "c1") (delta . "c\n")))
            (should-not (overlay-get overlay 'invisible))
            (should (jcode-emacs--tool-card-output-user-expanded card))
            (should (string-match-p "3 行" (jcode-emacs-test-folds--text ctx)))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-folds-reasoning-header-and-count ()
  "Reasoning folds show a visible summary line and keep an exact body."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-fold-reasoning")))
    (unwind-protect
        (let ((session (jcode-emacs-test--ctx-session ctx)))
          (jcode-emacs-test-folds--feed
           ctx "reasoning_delta" '((text . "line one\nline two\nline three")))
          (should (string-match-p "▸ 思考过程 · 3 行"
                                  (jcode-emacs-test-folds--text ctx)))
          (let ((overlay (car (jcode-emacs-test-folds--overlays session))))
            (should overlay)
            (should (eq (overlay-get overlay 'invisible) t))
            (with-current-buffer (jcode-emacs--session-buffer session)
              (should (equal (buffer-substring-no-properties
                              (overlay-start overlay) (overlay-end overlay))
                             "line one\nline two\nline three")))
            ;; Expand from the summary line and show the complete body.
            (with-current-buffer (jcode-emacs--session-buffer session)
              (goto-char (point-min))
              (should (search-forward "▸ 思考过程" nil t))
              (jcode-emacs-chat-toggle-fold))
            (should-not (overlay-get overlay 'invisible))
            (should (string-match-p "▾ 思考过程"
                                    (jcode-emacs-test-folds--text ctx)))
            (should-not (string-match-p "▸ 思考过程"
                                        (jcode-emacs-test-folds--text ctx)))
            ;; Appending while collapsed updates the visible line count.
            (with-current-buffer (jcode-emacs--session-buffer session)
              (jcode-emacs-chat-toggle-fold))
            (jcode-emacs-test-folds--feed
             ctx "reasoning_delta" '((text . "\nline four")))
            (should (string-match-p "▸ 思考过程 · 4 行"
                                    (jcode-emacs-test-folds--text ctx)))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-folds-expand-collapse-all-and-keymap ()
  "C-c j E/X cover tool and reasoning folds and appear in help."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-fold-all")))
    (unwind-protect
        (let ((session (jcode-emacs-test--ctx-session ctx)))
          (jcode-emacs-test-folds--feed
           ctx "tool_start" '((call_id . "c1") (name . "bash")))
          (jcode-emacs-test-folds--feed
           ctx "tool_done" '((call_id . "c1") (name . "bash")
                             (output . "one\ntwo\n")))
          (jcode-emacs-test-folds--feed
           ctx "reasoning_delta" '((text . "thinking")))
          (should (jcode-emacs-tools-expand-all-output session))
          (dolist (ov (jcode-emacs-test-folds--overlays session))
            (should-not (overlay-get ov 'invisible)))
          (should (string-match-p "▾ 思考过程"
                                  (jcode-emacs-test-folds--text ctx)))
          (should (jcode-emacs-tools-collapse-all-output session))
          (dolist (ov (jcode-emacs-test-folds--overlays session))
            (should (overlay-get ov 'invisible)))
          (should (string-match-p "▸ 思考过程 · 1 行"
                                  (jcode-emacs-test-folds--text ctx)))
          ;; The new keys resolve to the commands and help lists them.
          (should (eq (lookup-key jcode-emacs-command-map (kbd "E"))
                      #'jcode-emacs-tools-expand-all-output))
          (should (eq (lookup-key jcode-emacs-command-map (kbd "X"))
                      #'jcode-emacs-tools-collapse-all-output))
          (with-current-buffer (jcode-emacs-help)
            (should (string-match-p "jcode-emacs-tools-expand-all-output"
                                    (buffer-string)))
            (should (string-match-p "jcode-emacs-tools-collapse-all-output"
                                    (buffer-string)))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-folds-status-faces-and-warning-truncation ()
  "Error/warning/success status lines use their semantic faces."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-fold-faces")))
    (unwind-protect
        (let ((session (jcode-emacs-test--ctx-session ctx)))
          (jcode-emacs-render-insert-status session "boom" 'error)
          (jcode-emacs-render-insert-status session "careful" 'warning)
          (jcode-emacs-render-insert-status session "great" 'success)
          (should (eq (jcode-emacs-test-folds--face-at session "boom")
                      'jcode-emacs-error-face))
          (should (eq (jcode-emacs-test-folds--face-at session "careful")
                      'jcode-emacs-warning-face))
          (should (eq (jcode-emacs-test-folds--face-at session "great")
                      'jcode-emacs-success-face))
          (jcode-emacs-test-folds--feed
           ctx "error" '((message . "rate limit exceeded")))
          (should (eq (jcode-emacs-test-folds--face-at
                       session "rate limit exceeded")
                      'jcode-emacs-warning-face))
          (should (facep 'jcode-emacs-warning-face))
          (let* ((warning-spec (get 'jcode-emacs-warning-face 'face-defface-spec))
                 (warning-attrs (cdr (assq t warning-spec)))
                 (error-spec (get 'jcode-emacs-error-face 'face-defface-spec))
                 (error-attrs (cdr (assq t error-spec))))
            (should (eq (plist-get warning-attrs :inherit) 'warning))
            (should (eq (plist-get error-attrs :inherit) 'error))
            (should-not (plist-member warning-attrs :foreground))
            (should-not (plist-member warning-attrs :background)))
          ;; Truncation notice is a warning, not a neutral system line.
          (let ((jcode-emacs-tool-output-limit 5))
            (jcode-emacs-test-folds--feed
             ctx "tool_start" '((call_id . "c1") (name . "bash")))
            (jcode-emacs-test-folds--feed
             ctx "tool_done" '((call_id . "c1") (name . "bash")
                               (output . "0123456789")))
            (should (eq (jcode-emacs-test-folds--face-at
                         session "output truncated")
                        'jcode-emacs-warning-face))))
      (jcode-emacs-test--cleanup ctx))))

(provide 'jcode-emacs-test-folds)
;;; jcode-emacs-test-folds.el ends here
