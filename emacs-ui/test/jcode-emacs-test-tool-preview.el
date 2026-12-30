;;; jcode-emacs-test-tool-preview.el --- inline diff preview ERT tests -*- lexical-binding: t; -*-

;;; Commentary:

;; Coverage for #24: edit tool cards show a TUI-style partial diff
;; preview from tool input (apply_patch/patch/edit/multiedit/write/
;; replace), capped by `jcode-emacs-tool-preview-lines', visible even when
;; the output region is folded.

;;; Code:

(require 'ert)
(require 'cl-lib)
(require 'json)
(require 'jcode-emacs)
(require 'jcode-emacs-test-m1-helpers)

(defun jcode-emacs-test-tool-preview--frame (ev fields)
  "Build a runtime event frame hash-table for EV and alist FIELDS."
  (let ((frame (make-hash-table :test 'equal)))
    (puthash "v" 1 frame)
    (puthash "ev" ev frame)
    (dolist (field fields)
      (puthash (car field) (cdr field) frame))
    frame))

(defun jcode-emacs-test-tool-preview--json-patch (patch-text)
  "Return JSON input containing PATCH-TEXT."
  (json-encode (list (cons 'patch_text patch-text))))

(defun jcode-emacs-test-tool-preview--start-apply-patch (session call-id input)
  "Start CARD CALL-ID named apply_patch on SESSION and feed INPUT JSON."
  (jcode-emacs-tools-handle-start
   session
   (jcode-emacs-test-tool-preview--frame
    "tool_start" (list (cons "call_id" call-id)
                       (cons "name" "apply_patch"))))
  (jcode-emacs-tools-handle-input-delta
   session
   (jcode-emacs-test-tool-preview--frame
    "tool_input_delta" (list (cons "call_id" call-id)
                             (cons "delta" input)))))

(defun jcode-emacs-test-tool-preview--buffer-text (session)
  "Return SESSION's transcript without text properties."
  (with-current-buffer (jcode-emacs--session-buffer session)
    (buffer-substring-no-properties (point-min) (point-max))))

(defun jcode-emacs-test-tool-preview--visible-text (session)
  "Return transcript text visible under active invisible overlays."
  (with-current-buffer (jcode-emacs--session-buffer session)
    (let ((pos (point-min))
          chars)
      (while (< pos (point-max))
        (unless (cl-some (lambda (ov) (overlay-get ov 'invisible))
                         (overlays-at pos))
          (push (char-after pos) chars))
        (setq pos (1+ pos)))
      (concat (nreverse chars)))))

(defun jcode-emacs-test-tool-preview--line-face (session line-text)
  "Return face of the body of preview line `│ LINE-TEXT' in SESSION."
  (with-current-buffer (jcode-emacs--session-buffer session)
    (goto-char (point-min))
    (should (re-search-forward
             (concat "^│ " (regexp-quote line-text) "$") nil t))
    (get-text-property (+ (match-beginning 0) 2) 'face)))

(defun jcode-emacs-test-tool-preview--preview-lines (session)
  "Return all `│ ' prefixed lines currently in SESSION's transcript."
  (let (result)
    (dolist (line (split-string
                   (jcode-emacs-test-tool-preview--buffer-text session) "\n"))
      (when (string-prefix-p "│ " line)
        (push line result)))
    (nreverse result)))

(ert-deftest jcode-emacs-test-tool-preview-apply-patch-faces ()
  "apply_patch input renders a │-prefixed diff preview with diff faces."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-preview-faces"))
         (session (jcode-emacs-test--ctx-session ctx))
         (patch "--- a/f\n+++ b/f\n@@ -1 +1 @@\n-a\n+b\n")
         (input (jcode-emacs-test-tool-preview--json-patch patch)))
    (unwind-protect
        (progn
          (jcode-emacs-test-tool-preview--start-apply-patch
           session "p1" input)
          (let ((text (jcode-emacs-test-tool-preview--buffer-text session)))
            (should (string-match-p (regexp-quote "│ -a") text))
            (should (string-match-p (regexp-quote "│ +b") text))
            (should-not (string-match-p "行已隐藏" text)))
          (should (eq (jcode-emacs-test-tool-preview--line-face session "-a")
                      'diff-removed))
          (should (eq (jcode-emacs-test-tool-preview--line-face session "+b")
                      'diff-added)))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-tool-preview-limit-head-tail-and-variable ()
  "Long diffs show first/last halves plus hidden count; defcustom changes it."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-preview-limit"))
         (session (jcode-emacs-test--ctx-session ctx))
         (changes (concat (mapconcat (lambda (i) (format "-old%d\n" i))
                                     (number-sequence 0 9) "")
                          (mapconcat (lambda (i) (format "+new%d\n" i))
                                     (number-sequence 0 9) "")))
         (patch (concat "--- a/f\n+++ b/f\n@@ -1 +1 @@\n" changes))
         (input (jcode-emacs-test-tool-preview--json-patch patch))
         (card nil))
    (unwind-protect
        (progn
          (jcode-emacs-test-tool-preview--start-apply-patch
           session "p2" input)
          (setq card (jcode-emacs-tools--get-card session "p2"))
          (let ((text (jcode-emacs-test-tool-preview--buffer-text session)))
            (should (string-match-p (regexp-quote "│ -old0") text))
            (should (string-match-p (regexp-quote "│ -old5") text))
            (should-not (string-match-p (regexp-quote "│ -old6") text))
            (should (string-match-p (regexp-quote "│ +new4") text))
            (should (string-match-p (regexp-quote "│ +new9") text))
            (should-not (string-match-p (regexp-quote "│ +new3") text))
            (should (string-match-p (regexp-quote "… 8 行已隐藏") text))
            (should (= 1 (jcode-emacs-test--count "行已隐藏" text)))
            (should (= 12 (cl-count-if
                           (lambda (line)
                             (string-match-p "\\`│ [+-]" line))
                           (split-string text "\n")))))
          ;; The defcustom value controls the cap at render time.
          (let ((jcode-emacs-tool-preview-lines 4))
            (jcode-emacs-tools--render-preview session card))
          (let ((text (jcode-emacs-test-tool-preview--buffer-text session)))
            (should (string-match-p (regexp-quote "│ -old0") text))
            (should (string-match-p (regexp-quote "│ -old1") text))
            (should-not (string-match-p (regexp-quote "│ -old2") text))
            (should (string-match-p (regexp-quote "│ +new8") text))
            (should (string-match-p (regexp-quote "│ +new9") text))
            (should-not (string-match-p (regexp-quote "│ +new7") text))
            (should (string-match-p (regexp-quote "… 16 行已隐藏") text))
            (should (= 1 (jcode-emacs-test--count "行已隐藏" text)))
            (should (= 4 (cl-count-if
                          (lambda (line)
                            (string-match-p "\\`│ [+-]" line))
                          (split-string text "\n"))))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-tool-preview-visible-when-output-folded ()
  "Preview remains visible by default while completed output stays folded."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-preview-fold"))
         (session (jcode-emacs-test--ctx-session ctx))
         (patch "--- a/f\n+++ b/f\n@@ -1 +1 @@\n-a\n+b\n")
         (input (jcode-emacs-test-tool-preview--json-patch patch)))
    (unwind-protect
        (progn
          (jcode-emacs-test-tool-preview--start-apply-patch
           session "p3" input)
          (jcode-emacs-tools-handle-output-delta
           session
           (jcode-emacs-test-tool-preview--frame
            "tool_output_delta"
            '(("call_id" . "p3") ("delta" . "hidden output line\n"))))
          (jcode-emacs-tools-handle-done
           session
           (jcode-emacs-test-tool-preview--frame
            "tool_done"
            '(("call_id" . "p3") ("name" . "apply_patch")
              ("output" . ""))))
          (let* ((card (jcode-emacs-tools--get-card session "p3"))
                 (overlay (jcode-emacs--tool-card-output-fold-overlay card))
                 (raw (jcode-emacs-test-tool-preview--buffer-text session))
                 (visible
                  (jcode-emacs-test-tool-preview--visible-text session)))
            (should overlay)
            (should (eq (overlay-get overlay 'invisible) t))
            (should (string-match-p (regexp-quote "│ -a") raw))
            (should (string-match-p (regexp-quote "│ +b") raw))
            (should (string-match-p (regexp-quote "│ -a") visible))
            (should (string-match-p (regexp-quote "│ +b") visible))
            (should-not (string-match-p "hidden output line" visible))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-tool-preview-history-runtime-parity ()
  "History cards and runtime cards render the same preview for one input."
  (let* ((patch "--- a/f\n+++ b/f\n@@ -1 +1 @@\n-old\n+new\n")
         (input (jcode-emacs-test-tool-preview--json-patch patch))
         (ctx (jcode-emacs-test--new-session-ctx "s-preview-parity"))
         (session (jcode-emacs-test--ctx-session ctx))
         (tool (make-hash-table :test 'equal))
         (input-hash (make-hash-table :test 'equal))
         (msg (make-hash-table :test 'equal))
         (runtime-lines nil)
         (history-lines nil))
    (unwind-protect
        (progn
          (jcode-emacs-test-tool-preview--start-apply-patch
           session "p4" input)
          (setq runtime-lines
                (jcode-emacs-test-tool-preview--preview-lines session))
          (should runtime-lines)
          (puthash "patch_text" patch input-hash)
          (puthash "name" "apply_patch" tool)
          (puthash "id" "h4" tool)
          (puthash "input" input-hash tool)
          (puthash "role" "tool" msg)
          (puthash "content" "" msg)
          (puthash "tool" tool msg)
          (jcode-emacs-render-history session (list msg))
          (setq history-lines
                (jcode-emacs-test-tool-preview--preview-lines session))
          (should history-lines)
          (should (equal runtime-lines history-lines)))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-tool-preview-bash-unchanged-and-edit-shapes ()
  "Non-edit tools get no preview; edit/write/multiedit inputs still parse."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-preview-bash")))
    (unwind-protect
        (let ((session (jcode-emacs-test--ctx-session ctx)))
          (jcode-emacs-tools-handle-start
           session
           (jcode-emacs-test-tool-preview--frame
            "tool_start" '(("call_id" . "b1") ("name" . "bash"))))
          (jcode-emacs-tools-handle-input-delta
           session
           (jcode-emacs-test-tool-preview--frame
            "tool_input_delta"
            (list (cons "call_id" "b1")
                  (cons "delta"
                        (json-encode (list (cons 'cmd "ls")))))))
          (let ((text (jcode-emacs-test-tool-preview--buffer-text session)))
            (should-not (string-match-p "\\`│ [+-]" text))
            (should-not (string-match-p "│ " text)))
          (should-not
           (jcode-emacs-tools--preview-entries
            "bash" (json-encode (list (cons 'cmd "ls")))))
          ;; Direct shape coverage for the other edit tool names.
          (should (equal (mapcar #'cdr
                                 (jcode-emacs-tools--preview-entries
                                  "write"
                                  (json-encode
                                   (list (cons 'content "one\ntwo\n")))))
                         '("+one" "+two")))
          (let ((edit-lines
                 (mapcar #'cdr
                         (jcode-emacs-tools--preview-entries
                          "edit"
                          (json-encode
                           (list (cons 'old_string "same\nold\n")
                                 (cons 'new_string "same\nnew\n")))))))
            (should (member "-old" edit-lines))
            (should (member "+new" edit-lines))
            (should-not (member "-same" edit-lines)))
          (let ((multiedit-lines
                 (mapcar #'cdr
                         (jcode-emacs-tools--preview-entries
                          "multiedit"
                          (json-encode
                           (list (cons 'edits
                                       (vector (list (cons 'old_string "a\n")
                                                     (cons 'new_string "b\n")))))))))) 
            (should (member "-a" multiedit-lines))
            (should (member "+b" multiedit-lines))))
      (jcode-emacs-test--cleanup ctx))))

(provide 'jcode-emacs-test-tool-preview)

;;; jcode-emacs-test-tool-preview.el ends here
