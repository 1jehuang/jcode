;;; jcode-emacs-test-fold-affordances.el --- fold affordance ERT tests -*- lexical-binding: t; -*-

;;; Commentary:

;; Coverage for #26: tool-card fold glyphs and TAB hint, TAB toggling for
;; runtime/history/reasoning folds, expand/collapse-all coverage, gentle
;; no-fold message, and mouse-1 toggle via header text properties.

;;; Code:

(require 'ert)
(require 'cl-lib)
(require 'json)
(require 'jcode-emacs)
(require 'jcode-emacs-test-m1-helpers)

(defun jcode-emacs-test-fold-affordances--feed (ctx ev fields)
  "Feed JSON event EV with alist FIELDS into CTX and flush."
  (let* ((session (jcode-emacs-test--ctx-session ctx))
         (frame (append (list (cons 'v 1)
                              (cons 'ev ev)
                              (cons 'session_id (jcode-emacs--session-id session)))
                        fields)))
    (jcode-emacs-test--feed-text ctx (concat (json-encode frame) "\n"))
    (jcode-emacs-session-flush session)))

(defun jcode-emacs-test-fold-affordances--text (ctx)
  "Return CTX's transcript text."
  (jcode-emacs-test--buffer-string (jcode-emacs-test--ctx-session ctx)))

(defun jcode-emacs-test-fold-affordances--overlays (ctx)
  "Return all fold overlays in CTX's transcript."
  (with-current-buffer (jcode-emacs--session-buffer
                        (jcode-emacs-test--ctx-session ctx))
    (cl-remove-if-not (lambda (ov) (overlay-get ov 'jcode-emacs-fold))
                      (overlays-in (point-min) (point-max)))))

(defun jcode-emacs-test-fold-affordances--goto (ctx needle)
  "Move point to NEEDLE in CTX's transcript buffer."
  (with-current-buffer (jcode-emacs--session-buffer
                        (jcode-emacs-test--ctx-session ctx))
    (goto-char (point-min))
    (should (search-forward needle nil t))
    (match-beginning 0)))

(defun jcode-emacs-test-fold-affordances--card (ctx call-id)
  "Return CTX's tool card for CALL-ID."
  (gethash call-id (jcode-emacs--session-tools
                    (jcode-emacs-test--ctx-session ctx))))

(ert-deftest jcode-emacs-test-fold-affordances-tool-header-glyph-and-hint ()
  "Folded tool headers show ▸ and a toggleable TAB hint; expanded show ▾."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-aff-glyph")))
    (unwind-protect
        (let ((session (jcode-emacs-test--ctx-session ctx)))
          (jcode-emacs-test-fold-affordances--feed
           ctx "tool_start" '((call_id . "c1") (name . "bash")))
          (jcode-emacs-test-fold-affordances--feed
           ctx "tool_output_delta" '((call_id . "c1") (delta . "one\ntwo\n")))
          (jcode-emacs-test-fold-affordances--feed
           ctx "tool_done" '((call_id . "c1") (name . "bash") (output . "")))
          (let ((text (jcode-emacs-test-fold-affordances--text ctx)))
            (should (string-match-p "▸ \\[tool bash" text))
            (should (string-match-p "（TAB 展开）" text))
            (should-not (string-match-p "▾ \\[tool bash" text)))
          (with-current-buffer (jcode-emacs--session-buffer session)
            (goto-char (point-min))
            (should (search-forward "[tool bash" nil t))
            (jcode-emacs-chat-toggle-fold))
          (let ((text (jcode-emacs-test-fold-affordances--text ctx)))
            (should (string-match-p "▾ \\[tool bash" text))
            (should-not (string-match-p "▸ \\[tool bash" text))
            (should-not (string-match-p "（TAB 展开）" text)))
          (let ((jcode-emacs-fold-hint nil))
            (with-current-buffer (jcode-emacs--session-buffer session)
              (goto-char (point-min))
              (should (search-forward "[tool bash" nil t))
              (jcode-emacs-chat-toggle-fold))
            (let ((text (jcode-emacs-test-fold-affordances--text ctx)))
              (should (string-match-p "▸ \\[tool bash" text))
              (should-not (string-match-p "TAB 展开" text)))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-fold-affordances-tab-on-header-toggles ()
  "TAB on a folded tool-card header reveals its invisible output, then hides."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-aff-tab")))
    (unwind-protect
        (let* ((session (jcode-emacs-test--ctx-session ctx))
               (card nil)
               (overlay nil))
          (jcode-emacs-test-fold-affordances--feed
           ctx "tool_start" '((call_id . "c1") (name . "bash")))
          (jcode-emacs-test-fold-affordances--feed
           ctx "tool_output_delta" '((call_id . "c1") (delta . "secret body\n")))
          (jcode-emacs-test-fold-affordances--feed
           ctx "tool_done" '((call_id . "c1") (name . "bash") (output . "")))
          (setq card (jcode-emacs-test-fold-affordances--card ctx "c1")
                overlay (jcode-emacs--tool-card-output-fold-overlay card))
          (should (eq (overlay-get overlay 'invisible) t))
          (let ((pos (jcode-emacs-test-fold-affordances--goto ctx "[tool bash")))
            (with-current-buffer (jcode-emacs--session-buffer session)
              (goto-char (max (point-min) (1- pos)))
              (jcode-emacs-chat-toggle-fold))
            (should-not (overlay-get overlay 'invisible))
            (should (string-match-p "secret body"
                                    (jcode-emacs-test--buffer-string session)))
            (with-current-buffer (jcode-emacs--session-buffer session)
              (goto-char (max (point-min) (1- pos)))
              (jcode-emacs-chat-toggle-fold))
            (should (eq (overlay-get overlay 'invisible) t))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-fold-affordances-history-and-reasoning-tab ()
  "TAB toggles history cards and reasoning blocks as well as runtime cards."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-aff-ht")))
    (unwind-protect
        (let ((session (jcode-emacs-test--ctx-session ctx)))
          (jcode-emacs-render-history
           session
           (list (let ((m (make-hash-table :test 'equal)))
                   (puthash "role" "tool" m)
                   (puthash "content" "history body\n" m)
                   (let ((tool (make-hash-table :test 'equal)))
                     (puthash "id" "h1" tool)
                     (puthash "name" "read" tool)
                     (puthash "input" "{\"path\":\"x\"}" tool)
                     (puthash "tool" tool m))
                   m)))
          (jcode-emacs-test-fold-affordances--feed
           ctx "reasoning_delta" '((text . "thinking text")))
          (let* ((overlays (jcode-emacs-test-fold-affordances--overlays ctx))
                 (history-overlay
                  (cl-find-if (lambda (ov)
                                (let ((card (overlay-get ov 'jcode-emacs-tool-card)))
                                  (and card (equal (jcode-emacs--tool-card-call-id
                                                    card)
                                                   "h1"))))
                              overlays))
                 (reasoning-overlay
                  (cl-find-if (lambda (ov)
                                (overlay-get ov 'jcode-emacs-reasoning-block))
                              overlays)))
            (should history-overlay)
            (should reasoning-overlay)
            ;; History card header has fold glyph + hint and TAB expands it.
            (should (string-match-p "▸ \\[tool read" (jcode-emacs-test-fold-affordances--text ctx)))
            (let ((pos (jcode-emacs-test-fold-affordances--goto ctx "[tool read")))
              (with-current-buffer (jcode-emacs--session-buffer session)
                (goto-char pos)
                (jcode-emacs-chat-toggle-fold))
              (should-not (overlay-get history-overlay 'invisible))
              (should (string-match-p "▾ \\[tool read"
                                      (jcode-emacs-test-fold-affordances--text ctx)))
              (with-current-buffer (jcode-emacs--session-buffer session)
                (goto-char pos)
                (jcode-emacs-chat-toggle-fold))
              (should (eq (overlay-get history-overlay 'invisible) t)))
            ;; Reasoning header TAB expands and folds.
            (let ((pos (jcode-emacs-test-fold-affordances--goto ctx "▸ 思考过程")))
              (with-current-buffer (jcode-emacs--session-buffer session)
                (goto-char pos)
                (jcode-emacs-chat-toggle-fold))
              (should-not (overlay-get reasoning-overlay 'invisible))
              (with-current-buffer (jcode-emacs--session-buffer session)
                (goto-char pos)
                (jcode-emacs-chat-toggle-fold))
              (should (eq (overlay-get reasoning-overlay 'invisible) t)))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-fold-affordances-expand-collapse-all ()
  "C-c j E/X functions expand and collapse history, runtime and reasoning."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-aff-all")))
    (unwind-protect
        (let ((session (jcode-emacs-test--ctx-session ctx)))
          (jcode-emacs-render-history
           session
           (list (let ((m (make-hash-table :test 'equal)))
                   (puthash "role" "tool" m)
                   (puthash "content" "history body\n" m)
                   (let ((tool (make-hash-table :test 'equal)))
                     (puthash "id" "h1" tool)
                     (puthash "name" "read" tool)
                     (puthash "tool" tool m))
                   m)))
          (jcode-emacs-test-fold-affordances--feed
           ctx "tool_start" '((call_id . "c1") (name . "bash")))
          (jcode-emacs-test-fold-affordances--feed
           ctx "tool_done" '((call_id . "c1") (name . "bash")
                             (output . "runtime body\n")))
          (jcode-emacs-test-fold-affordances--feed
           ctx "reasoning_delta" '((text . "thinking")))
          (should (>= (length (jcode-emacs-test-fold-affordances--overlays ctx)) 3))
          (jcode-emacs-tools-expand-all-output session)
          (dolist (ov (jcode-emacs-test-fold-affordances--overlays ctx))
            (should-not (overlay-get ov 'invisible)))
          (let ((text (jcode-emacs-test-fold-affordances--text ctx)))
            (should (string-match-p "▾ \\[tool read" text))
            (should (string-match-p "▾ \\[tool bash" text))
            (should (string-match-p "▾ 思考过程" text)))
          (jcode-emacs-tools-collapse-all-output session)
          (dolist (ov (jcode-emacs-test-fold-affordances--overlays ctx))
            (should (overlay-get ov 'invisible)))
          (let ((text (jcode-emacs-test-fold-affordances--text ctx)))
            (should (string-match-p "▸ \\[tool read" text))
            (should (string-match-p "▸ \\[tool bash" text))
            (should (string-match-p "▸ 思考过程" text))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-fold-affordances-no-fold-gentle-message ()
  "Toggling at a non-foldable point returns nil and only messages."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-aff-none")))
    (unwind-protect
        (let ((session (jcode-emacs-test--ctx-session ctx))
              (message-text nil))
          (jcode-emacs-test--feed-text ctx "{\"v\":1,\"ev\":\"text_delta\",\"session_id\":\"s-aff-none\",\"text\":\"plain\",\"message_id\":\"m1\"}\n")
          (jcode-emacs-session-flush session)
          (with-current-buffer (jcode-emacs--session-buffer session)
            (goto-char (point-min))
            (cl-letf (((symbol-function 'message)
                       (lambda (format-string &rest args)
                         (setq message-text (apply #'format format-string args))
                         nil)))
              (should-not (jcode-emacs-chat-toggle-fold))
              (should (string-match-p "没有可折叠内容" message-text)))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-fold-affordances-mouse-1-on-header ()
  "Fold header text carries a keymap with a working mouse-1 binding."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-aff-mouse")))
    (unwind-protect
        (let* ((session (jcode-emacs-test--ctx-session ctx))
               (card nil)
               (overlay nil))
          (jcode-emacs-test-fold-affordances--feed
           ctx "tool_start" '((call_id . "c1") (name . "bash")))
          (jcode-emacs-test-fold-affordances--feed
           ctx "tool_done" '((call_id . "c1") (name . "bash")
                             (output . "mouse body\n")))
          (setq card (jcode-emacs-test-fold-affordances--card ctx "c1")
                overlay (jcode-emacs--tool-card-output-fold-overlay card))
          (let ((pos (jcode-emacs-test-fold-affordances--goto ctx "[tool bash")))
            (with-current-buffer (jcode-emacs--session-buffer session)
              (goto-char pos)
              (let ((keymap (get-text-property (point) 'keymap)))
                (should keymap)
                (should (eq (lookup-key keymap [mouse-1])
                            #'jcode-emacs-render-mouse-toggle-fold)))
              ;; Calling the mouse command (point fallback) toggles the fold.
              (jcode-emacs-render-mouse-toggle-fold)
              (should-not (overlay-get overlay 'invisible))
              (should (string-match-p "▾ \\[tool bash"
                                      (jcode-emacs-test--buffer-string session)))
              (jcode-emacs-render-mouse-toggle-fold)
              (should (eq (overlay-get overlay 'invisible) t)))))
      (jcode-emacs-test--cleanup ctx))))

(provide 'jcode-emacs-test-fold-affordances)

;;; jcode-emacs-test-fold-affordances.el ends here
