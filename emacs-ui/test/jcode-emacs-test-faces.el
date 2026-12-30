;;; jcode-emacs-test-faces.el --- semantic glyph/face ERT tests -*- lexical-binding: t; -*-

;;; Commentary:

;; Coverage for #15: semantic faces inheriting standard Emacs faces,
;; status glyphs in tool cards/panels/header, tool output `│ ' prefixes,
;; and user-message `› ' prefix faces.

;;; Code:

(require 'ert)
(require 'cl-lib)
(require 'json)
(require 'jcode-emacs)
(require 'jcode-emacs-test-m1-helpers)

(defconst jcode-emacs-test-faces--faces
  '(jcode-emacs-running-face
    jcode-emacs-success-face
    jcode-emacs-error-icon-face
    jcode-emacs-warning-face
    jcode-emacs-pending-face
    jcode-emacs-timeout-face
    jcode-emacs-idle-face
    jcode-emacs-user-prefix-face
    jcode-emacs-border-face
    jcode-emacs-link-face
    jcode-emacs-tool-name-face
    jcode-emacs-diff-add-face
    jcode-emacs-diff-del-face
    jcode-emacs-header-icon-face
    jcode-emacs-header-name-face
    jcode-emacs-header-session-face
    jcode-emacs-commit-face
    jcode-emacs-asap-face
    jcode-emacs-info-face)
  "Semantic faces added for TUI parity.")

(defun jcode-emacs-test-faces--feed (ctx ev fields)
  "Feed JSON event EV with FIELDS into CTX and flush it."
  (let* ((session (jcode-emacs-test--ctx-session ctx))
         (frame (append (list (cons 'v 1)
                              (cons 'ev ev)
                              (cons 'session_id
                                    (jcode-emacs--session-id session)))
                        fields)))
    (jcode-emacs-test--feed-text ctx (concat (json-encode frame) "\n"))
    (jcode-emacs-session-flush session)))

(defun jcode-emacs-test-faces--face-at (session needle)
  "Return the face at the first NEEDLE in SESSION's transcript."
  (with-current-buffer (jcode-emacs--session-buffer session)
    (goto-char (point-min))
    (should (search-forward needle nil t))
    (get-text-property (match-beginning 0) 'face)))

(ert-deftest jcode-emacs-test-faces-definitions-inherit-standard ()
  "Every new semantic face inherits a standard face and has TUI docs."
  (should (>= (length jcode-emacs-test-faces--faces) 10))
  (dolist (face jcode-emacs-test-faces--faces)
    (should (facep face))
    (let* ((spec (get face 'face-defface-spec))
           (attrs (and spec (cdr (assq t spec)))))
      (should attrs)
      (should (plist-member attrs :inherit))
      (should-not (plist-member attrs :foreground))
      (should-not (plist-member attrs :background)))
    (let ((doc (documentation-property face 'face-documentation)))
      (should (and (stringp doc) (string-match-p "TUI" doc))))))

(ert-deftest jcode-emacs-test-faces-tool-glyphs-and-output-prefix ()
  "Tool cards use ●/✓/✗ glyphs, diff counts, and │ output prefixes."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-faces-tool")))
    (unwind-protect
        (let ((session (jcode-emacs-test--ctx-session ctx)))
          (jcode-emacs-test-faces--feed
           ctx "tool_start" '((call_id . "c1") (name . "read")))
          (should (string-match-p "●" (jcode-emacs-test--buffer-string session)))
          (should (eq (jcode-emacs-test-faces--face-at session "●")
                      'jcode-emacs-running-face))
          (jcode-emacs-test-faces--feed
           ctx "tool_input_delta" '((call_id . "c1") (delta . "{\"path\":\"x\"}")))
          (jcode-emacs-test-faces--feed
           ctx "tool_done"
           '((call_id . "c1") (name . "read")
             (output . "--- a/f\n+++ b/f\n@@ -1 +1 @@\n-old\n+new\n")))
          (let ((text (jcode-emacs-test--buffer-string session)))
            (should (string-match-p "✓" text))
            (should (string-match-p "+1" text))
            (should (string-match-p "−1" text))
            (should (string-match-p (regexp-quote "│ --- a/f") text))
            (should-not (string-match-p "input:" text))
            (should-not (string-match-p "output:" text)))
          (should (eq (jcode-emacs-test-faces--face-at session "✓")
                      'jcode-emacs-success-face))
          (should (eq (jcode-emacs-test-faces--face-at session "+1")
                      'jcode-emacs-diff-add-face))
          (should (eq (jcode-emacs-test-faces--face-at session "−1")
                      'jcode-emacs-diff-del-face))
          ;; The dim summary uses a real defined face.
          (should (eq (jcode-emacs-test-faces--face-at
                       session "{\"path\":\"x\"}")
                      'jcode-emacs-idle-face))
          ;; Every output line's prefix is border/dim, not tool face.
          (with-current-buffer (jcode-emacs--session-buffer session)
            (goto-char (point-min))
            (let ((faces nil))
              (while (search-forward "│ " nil t)
                (push (get-text-property (match-beginning 0) 'face) faces))
              (should (>= (length faces) 3))
              (dolist (face faces)
                (should (eq face 'jcode-emacs-border-face)))))
          ;; Failed status gets the error glyph.
          (jcode-emacs-test-faces--feed
           ctx "tool_start" '((call_id . "c2") (name . "bash")))
          (jcode-emacs-test-faces--feed
           ctx "tool_done"
           '((call_id . "c2") (name . "bash") (output . "") (error . "boom")))
          (should (string-match-p "✗" (jcode-emacs-test--buffer-string session)))
          (should (eq (jcode-emacs-test-faces--face-at session "✗")
                      'jcode-emacs-error-icon-face)))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-faces-user-prefix-and-panels ()
  "User prefix and todo/header glyphs use their semantic faces."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-faces-panels")))
    (unwind-protect
        (let ((session (jcode-emacs-test--ctx-session ctx)))
          ;; User message prefix.
          (jcode-emacs-render-user-message session "hello")
          (should (string-match-p "› hello" (jcode-emacs-test--buffer-string session)))
          (should (eq (jcode-emacs-test-faces--face-at session "›")
                      'jcode-emacs-user-prefix-face))
          ;; Todo status glyphs.
          (let* ((ht (lambda (&rest kvs)
                       (let ((h (make-hash-table :test 'equal)))
                         (while kvs (puthash (pop kvs) (pop kvs) h))
                         h)))
                 (snapshot (funcall ht
                                    "todos"
                                    (list (funcall ht "id" "t1"
                                                   "content" "one"
                                                   "status" "pending")
                                          (funcall ht "id" "t2"
                                                   "content" "two"
                                                   "status" "in_progress")
                                          (funcall ht "id" "t3"
                                                   "content" "three"
                                                   "status" "completed")))))
            (jcode-emacs-panels--render-todos snapshot)
            (with-current-buffer jcode-emacs-panels-todos-buffer-name
              (let ((text (buffer-string)))
                (should (string-match-p "\\[○\\] (pending) one" text))
                (should (string-match-p "\\[●\\] (in_progress) two" text))
                (should (string-match-p "\\[✓\\] (completed) three" text))
                (goto-char (point-min))
                (should (search-forward "✓" nil t))
                (should (eq (get-text-property (match-beginning 0) 'face)
                            'jcode-emacs-success-face)))))
          ;; Header status glyph and model face.
          (setf (jcode-emacs--session-status session) "generating"
                (jcode-emacs--session-provider session) "anthropic"
                (jcode-emacs--session-model session) "claude-opus-5")
          (let ((header (jcode-emacs-session-header-line session)))
            (should (string-match-p "● generating" header))
            (should-not (string-match-p "anthropic/claude-opus-5" header))
            (should (eq (get-text-property
                         (string-match "●" header) 'face header)
                        'jcode-emacs-running-face)))
          (let ((input-header (jcode-emacs-input-header-line session)))
            (should (string-match-p "◆ anthropic/claude-opus-5" input-header))
            (should (eq (get-text-property
                         (string-match "◆" input-header) 'face input-header)
                        'jcode-emacs-header-icon-face))))
      (let ((buf (get-buffer jcode-emacs-panels-todos-buffer-name)))
        (when (buffer-live-p buf) (kill-buffer buf)))
      (jcode-emacs-test--cleanup ctx))))


(ert-deftest jcode-emacs-test-faces-output-prefixes-per-line ()
  "Each output line keeps the dim border prefix after insert-output."
  (with-temp-buffer
    (jcode-emacs-tools--insert-output "one\ntwo\n")
    (should (equal (buffer-substring-no-properties (point-min) (point-max))
                   "│ one\n│ two\n"))
    (goto-char (point-min))
    (let ((prefixes 0))
      (while (search-forward "│ " nil t)
        (setq prefixes (1+ prefixes))
        (should (eq (get-text-property (match-beginning 0) 'face)
                    'jcode-emacs-border-face)))
      (should (= prefixes 2)))
    (goto-char (point-min))
    (should (search-forward "one" nil t))
    (should (eq (get-text-property (match-beginning 0) 'face)
                'jcode-emacs-tool-face))))

(provide 'jcode-emacs-test-faces)
;;; jcode-emacs-test-faces.el ends here
