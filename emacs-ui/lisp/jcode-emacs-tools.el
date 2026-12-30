;;; jcode-emacs-tools.el --- tool cards, diff, cancel and soft interrupts -*- lexical-binding: t; -*-

;; Copyright (C) 2026 jcode contributors

;; This file is part of jcode-emacs.

;;; Commentary:

;; M2 execution visibility: per-`call_id' tool cards (start/input/exec/
;; output/done), spinner state, output truncation with TAB expansion,
;; unified diff highlighting, cancel and soft-interrupt commands, and
;; background progress tasks.

;;; Code:

(require 'cl-lib)
(require 'json)
(require 'subr-x)
(require 'diff-mode)
(require 'jcode-emacs-session)
(require 'jcode-emacs-render)

(defvar jcode-emacs-tool-output-limit 8192
  "Maximum visible bytes of tool output before folding.
This variable is `defcustom'-ed in `jcode-emacs.el'.")

(defvar jcode-emacs-tool-preview-lines 12
  "Maximum diff preview lines shown for edit tool cards.
This variable is `defcustom'-ed in `jcode-emacs.el'.")

(defvar jcode-emacs-fold-hint t
  "When non-nil, folded tool-card headers end with a TAB expansion hint.
This variable is `defcustom'-ed in `jcode-emacs.el'.")

(defconst jcode-emacs-tools-spinner-frames
  '("⠋" "⠙" "⠹" "⠸" "⠼" "⠴" "⠦" "⠧" "⠇" "⠏")
  "Spinner frames used in running tool card headers.")

(defvar jcode-emacs-tools--soft-interrupt-counter 0
  "Counter used to generate soft interrupt client ids.")

(cl-defstruct (jcode-emacs--tool-card (:constructor jcode-emacs--tool-card-create))
  "Rendering record for one tool call card, keyed by call_id."
  call-id
  name
  start
  header-end
  input-end
  output-start
  output-end
  status
  spinner-index
  output-full
  input-text
  output-overlay
  output-fold-overlay
  output-user-expanded
  output-folded
  output-done
  error)

;;; Formatting helpers

(defun jcode-emacs-tools--status-glyph (status)
  "Return the TUI status glyph for tool STATUS."
  (pcase status
    ('done "✓")
    ('error "✗")
    ('pending "○")
    ('running "●")
    (_ "·")))

(defun jcode-emacs-tools--status-icon-face (status)
  "Return the semantic face for tool STATUS."
  (pcase status
    ('done 'jcode-emacs-success-face)
    ('error 'jcode-emacs-error-icon-face)
    ('pending 'jcode-emacs-pending-face)
    ('running 'jcode-emacs-running-face)
    (_ 'jcode-emacs-idle-face)))

(defun jcode-emacs-tools--status-label-face (status)
  "Return the face for the status label of tool STATUS."
  (pcase status
    ('done 'jcode-emacs-success-face)
    ('error 'jcode-emacs-error-icon-face)
    ('pending 'jcode-emacs-pending-face)
    ('running 'jcode-emacs-asap-face)
    (_ 'jcode-emacs-idle-face)))

(defun jcode-emacs-tools--summary (input)
  "Return a one-line dim summary from tool INPUT, or nil."
  (when (and (stringp input) (not (string-empty-p input)))
    (let ((text (replace-regexp-in-string "[\n\r]+" " " input)))
      (setq text (string-trim text))
      (unless (string-empty-p text)
        (truncate-string-to-width text 60 nil nil "…")))))

(defun jcode-emacs-tools--diff-counts (text)
  "Return (ADDED . REMOVED) line counts for unified-diff TEXT, or nil."
  (when (and (stringp text) (not (string-empty-p text)))
    (let ((add 0) (del 0))
      (dolist (line (split-string text "\n"))
        (cond
         ((or (string-prefix-p "+++" line)
              (string-prefix-p "---" line))
          nil)
         ((string-prefix-p "+" line) (setq add (1+ add)))
         ((string-prefix-p "-" line) (setq del (1+ del)))))
      (when (or (> add 0) (> del 0))
        (cons add del)))))

(defun jcode-emacs-tools--human-bytes (bytes)
  "Format BYTES as a compact human-readable string."
  (cond
   ((< bytes 1024) (format "%d B" bytes))
   ((< bytes (* 1024 1024)) (format "%.1f KB" (/ bytes 1024.0)))
   (t (format "%.1f MB" (/ bytes (* 1024.0 1024.0))))))

(defun jcode-emacs-tools--output-stats (text)
  "Return a compact `N 行 · SIZE' summary for TEXT, or nil."
  (when (and (stringp text) (not (string-empty-p text)))
    (format "%d 行 · %s"
            (jcode-emacs-render--line-count text)
            (jcode-emacs-tools--human-bytes (string-bytes text)))))

(defun jcode-emacs-tools--card-fold-state (card)
  "Return CARD's fold state as `folded', `expanded', or nil when absent.
The state reflects whether CARD currently has foldable overlays and
whether the user expanded them."
  (when (or (jcode-emacs--tool-card-output-overlay card)
            (jcode-emacs--tool-card-output-fold-overlay card))
    (if (jcode-emacs--tool-card-output-user-expanded card)
        'expanded
      'folded)))

(defun jcode-emacs-tools--header-text (name status _spinner-index
                                            &optional summary diff
                                            output-stats error-text
                                            fold-state)
  "Return the header line for tool NAME with STATUS.
SPINNER-INDEX is kept for animation bookkeeping but is not rendered;
SUMMARY, DIFF (ADDED . REMOVED), OUTPUT-STATS and ERROR-TEXT are optional
dim/diff/warning segments.  FOLD-STATE is `folded', `expanded', or nil;
folded headers get a leading `▸' and, when `jcode-emacs-fold-hint' is
non-nil, a trailing `（TAB 展开）' hint, while expanded headers get `▾'."
  (let* ((icon (jcode-emacs-tools--status-glyph status))
         (icon-face (jcode-emacs-tools--status-icon-face status))
         (label-face (jcode-emacs-tools--status-label-face status)))
    (concat
     (when fold-state
       (propertize (if (eq fold-state 'folded) "▸ " "▾ ")
                   'face 'jcode-emacs-border-face))
     "[tool "
     (propertize name 'face 'jcode-emacs-tool-name-face)
     " "
     (propertize icon 'face icon-face)
     " "
     (propertize (symbol-name status) 'face label-face)
     (when summary
       (concat " " (propertize "·" 'face 'jcode-emacs-border-face)
               " " (propertize summary 'face 'jcode-emacs-idle-face)))
     (when diff
       (concat " "
               (propertize (format "+%d" (car diff))
                           'face 'jcode-emacs-diff-add-face)
               " "
               (propertize (format "−%d" (cdr diff))
                           'face 'jcode-emacs-diff-del-face)))
     (when output-stats
       (concat " " (propertize "·" 'face 'jcode-emacs-border-face)
               " " (propertize output-stats 'face 'jcode-emacs-idle-face)))
     (when (and error-text (not (string-empty-p error-text)))
       (concat " " (propertize "✗ 1 error"
                               'face 'jcode-emacs-error-icon-face)))
     "]"
     (when (and (eq fold-state 'folded)
                (if (boundp 'jcode-emacs-fold-hint)
                    jcode-emacs-fold-hint
                  t))
       (propertize " （TAB 展开）" 'face 'jcode-emacs-idle-face)))))

(defun jcode-emacs-tools--prefix-bytes (string max-bytes)
  "Return the character count of the longest prefix of STRING within MAX-BYTES."
  (let ((acc 0)
        (i 0)
        (n (length string)))
    (while (and (< i n)
                (let ((b (string-bytes (substring string i (1+ i)))))
                  (and (<= (+ acc b) max-bytes)
                       (setq acc (+ acc b)))))
      (setq i (1+ i)))
    i))

(defun jcode-emacs-tools--diff-p (text)
  "Return non-nil when TEXT looks like a unified diff."
  (and (stringp text)
       (or (string-match-p "^diff --git " text)
           (string-match-p "^@@ " text)
           (and (string-match-p "^--- " text)
                (string-match-p "^\\+\\+\\+ " text)))))

(defun jcode-emacs-tools--apply-diff-faces (start end)
  "Apply diff-mode faces to unified diff lines in buffer region START..END."
  (save-excursion
    (goto-char start)
    (while (< (point) end)
      (let* ((line-start (point))
             (line-end (line-end-position))
             (raw (buffer-substring-no-properties (point) (line-end-position)))
             (prefixed (string-prefix-p "│ " raw))
             (line (if prefixed (substring raw 2) raw))
             (body-start (+ line-start (if prefixed 2 0))))
        (cond
         ((or (string-match-p "^diff --git " line)
              (string-match-p "^\\+\\+\\+ " line)
              (string-match-p "^--- " line))
          (add-text-properties body-start line-end '(face diff-file-header)))
         ((string-match-p "^@@ " line)
          (add-text-properties body-start line-end '(face diff-hunk-header)))
         ((string-match-p "^\\+" line)
          (add-text-properties body-start line-end '(face diff-added)))
         ((string-match-p "^-" line)
          (add-text-properties body-start line-end '(face diff-removed))))
        (forward-line 1)))))

;;; Inline diff previews for edit tools

(defun jcode-emacs-tools--canonical-name (name)
  "Return the canonical tool NAME used for edit-tool matching."
  (let ((name (if (and (stringp name)
                       (string-prefix-p "functions." name))
                  (substring name (length "functions."))
                name)))
    (pcase name
      ((or "shell_exec" "shell" "Bash") "bash")
      ("Write" "write")
      ("Edit" "edit")
      ("MultiEdit" "multiedit")
      ("Patch" "patch")
      ("ApplyPatch" "apply_patch")
      (_ name))))

(defun jcode-emacs-tools--edit-tool-name (name)
  "Return canonical edit tool NAME when NAME is an edit tool, else nil."
  (let ((canonical (jcode-emacs-tools--canonical-name name)))
    (and (member canonical
                 '("write" "edit" "multiedit" "patch" "apply_patch" "replace"))
         canonical)))

(defun jcode-emacs-tools--parse-input (rect)
  "Parse edit tool input RECT (JSON string or hash-table) into a hash, or nil."
  (cond
   ((hash-table-p rect) rect)
   ((and (stringp rect) (not (string-empty-p rect)))
    (condition-case nil
        (let ((json-object-type 'hash-table)
              (json-array-type 'list)
              (json-key-type 'string))
          (json-read-from-string rect))
      (error nil)))
   (t nil)))

(defun jcode-emacs-tools--input-string (input key)
  "Return string INPUT[KEY] when present, else nil."
  (let ((value (and (hash-table-p input) (gethash key input))))
    (and (stringp value) value)))

(defun jcode-emacs-tools--split-lines (text)
  "Split TEXT into source lines without a trailing empty element."
  (if (or (not (stringp text)) (string-empty-p text))
      nil
    (let ((lines (split-string text "\n")))
      (if (and (> (length lines) 1)
               (string-empty-p (car (last lines))))
          (butlast lines)
        lines))))

(defun jcode-emacs-tools--diff-lines-from-strings (old new)
  "Return changed lines between OLD and NEW as `+LINE'/`-LINE' strings."
  (let* ((old-lines (jcode-emacs-tools--split-lines old))
         (new-lines (jcode-emacs-tools--split-lines new))
         (n (length old-lines))
         (m (length new-lines)))
    (cond
     ((and (zerop n) (zerop m)) nil)
     ((or (zerop n)
          (zerop m)
          (> (* n m) 200000))
      (append (mapcar (lambda (line) (concat "-" line)) old-lines)
              (mapcar (lambda (line) (concat "+" line)) new-lines)))
     (t
      (let ((table (make-vector (1+ n) nil)))
        (dotimes (i (1+ n)) (aset table i (make-vector (1+ m) 0)))
        (let ((i (1- n)))
          (while (>= i 0)
            (let ((j (1- m)))
              (while (>= j 0)
                (if (equal (nth i old-lines) (nth j new-lines))
                    (aset (aref table i) j
                          (1+ (aref (aref table (1+ i)) (1+ j))))
                  (aset (aref table i) j
                        (max (aref (aref table (1+ i)) j)
                             (aref (aref table i) (1+ j)))))
                (setq j (1- j))))
            (setq i (1- i))))
        (let ((i 0) (j 0) result)
          (while (and (< i n) (< j m))
            (cond
             ((equal (nth i old-lines) (nth j new-lines))
              (setq i (1+ i) j (1+ j)))
             ((>= (aref (aref table (1+ i)) j)
                  (aref (aref table i) (1+ j)))
              (push (concat "-" (nth i old-lines)) result)
              (setq i (1+ i)))
             (t
              (push (concat "+" (nth j new-lines)) result)
              (setq j (1+ j)))))
          (while (< i n)
            (push (concat "-" (nth i old-lines)) result)
            (setq i (1+ i)))
          (while (< j m)
            (push (concat "+" (nth j new-lines)) result)
            (setq j (1+ j)))
          (nreverse result)))))))

(defun jcode-emacs-tools--collect-diff-lines (text)
  "Collect `+LINE'/`-LINE' diff lines from patch TEXT, TUI-style."
  (when (and (stringp text) (not (string-empty-p text)))
    (let (lines)
      (dolist (raw (split-string text "\n"))
        (let* ((line (replace-regexp-in-string "\r$" "" raw))
               (trimmed (string-trim line)))
          (cond
           ((or (string-empty-p trimmed)
                (string= trimmed "...")
                (string-prefix-p "diff --git " trimmed)
                (string-prefix-p "index " trimmed)
                (string-prefix-p "--- " trimmed)
                (string-prefix-p "+++ " trimmed)
                (string-prefix-p "@@ " trimmed)
                (string-prefix-p "\\ No newline" trimmed)
                (string-prefix-p "*** " trimmed))
            nil)
           ((or (string-prefix-p "+" line)
                (string-prefix-p "-" line))
            (push line lines))
           (t
            ;; Numbered summary lines like "12 + text" / "12 - text".
            (let* ((numbered (string-trim-left line))
                   (digits (and (string-match "\\`[0-9]+" numbered)
                                (match-end 0))))
              (when (and digits
                         (let ((rest (substring numbered digits)))
                           (or (string-prefix-p "+ " rest)
                               (string-prefix-p "- " rest))))
                (push numbered lines)))))))
      (nreverse lines))))

(defun jcode-emacs-tools--multiedit-lines (input)
  "Collect preview diff lines from multiedit INPUT edits array."
  (let* ((edits (and (hash-table-p input) (gethash "edits" input)))
         (edits (cond ((vectorp edits) (append edits nil))
                      ((listp edits) edits)
                      (t nil)))
         (lines nil))
    (dolist (edit edits)
      (when (hash-table-p edit)
        (let ((old (or (jcode-emacs-tools--input-string edit "old_string") ""))
              (new (or (jcode-emacs-tools--input-string edit "new_string") "")))
          (unless (and (string-empty-p old) (string-empty-p new))
            (setq lines
                  (append lines
                          (jcode-emacs-tools--diff-lines-from-strings old new)))))))
    lines))

(defun jcode-emacs-tools--input-diff-lines (name input)
  "Return preview diff lines for edit tool NAME from parsed INPUT."
  (let* ((tool (jcode-emacs-tools--edit-tool-name name))
         (input (jcode-emacs-tools--parse-input input)))
    (when (and tool (hash-table-p input))
      (let ((edits (gethash "edits" input)))
        (pcase tool
          ("edit"
           (if (and edits (or (vectorp edits) (listp edits)))
               (jcode-emacs-tools--multiedit-lines input)
             (jcode-emacs-tools--diff-lines-from-strings
              (or (jcode-emacs-tools--input-string input "old_string") "")
              (or (jcode-emacs-tools--input-string input "new_string") ""))))
          ("replace"
           (let ((old (or (jcode-emacs-tools--input-string input "old_string")
                          (jcode-emacs-tools--input-string input "old")
                          ""))
                 (new (or (jcode-emacs-tools--input-string input "new_string")
                          (jcode-emacs-tools--input-string input "new")
                          "")))
             (if (or (not (string-empty-p old)) (not (string-empty-p new)))
                 (jcode-emacs-tools--diff-lines-from-strings old new)
               (or (jcode-emacs-tools--collect-diff-lines
                    (jcode-emacs-tools--input-string input "patch_text"))
                   (let ((content (jcode-emacs-tools--input-string input "content")))
                     (and content
                          (mapcar (lambda (line) (concat "+" line))
                                  (jcode-emacs-tools--split-lines content))))))))
          ("multiedit" (jcode-emacs-tools--multiedit-lines input))
          ("write"
           (let ((content (or (jcode-emacs-tools--input-string input "content") "")))
             (mapcar (lambda (line) (concat "+" line))
                     (jcode-emacs-tools--split-lines content))))
          ((or "patch" "apply_patch")
           (jcode-emacs-tools--collect-diff-lines
            (jcode-emacs-tools--input-string input "patch_text")))
          (_ nil))))))

(defun jcode-emacs-tools--preview-entries (name input)
  "Return preview ENTRIES for NAME/INPUT.
Each entry is (KIND . TEXT); KIND is `diff' or `hidden'."
  (let ((lines (jcode-emacs-tools--input-diff-lines name input)))
    (when lines
      (let* ((limit (if (boundp 'jcode-emacs-tool-preview-lines)
                        (max 0 jcode-emacs-tool-preview-lines)
                      12))
             (total (length lines)))
        (if (<= total limit)
            (mapcar (lambda (line) (cons 'diff line)) lines)
          (let* ((head (/ (+ limit 1) 2))
                 (tail (- limit head))
                 (shown (+ head tail))
                 (hidden (- total shown))
                 (before (cl-subseq lines 0 head))
                 (after (cl-subseq lines (- total tail))))
            (append
             (mapcar (lambda (line) (cons 'diff line)) before)
             (list (cons 'hidden (format "… %d 行已隐藏" hidden)))
             (mapcar (lambda (line) (cons 'diff line)) after))))))))

(defun jcode-emacs-tools--render-preview (session card)
  "Render CARD's inline diff preview region on SESSION.
Preview sits between the header line and the output region so it stays
visible even while the output is folded."
  (let* ((buf (jcode-emacs--session-buffer session))
         (ostart (jcode-emacs--tool-card-output-start card))
         (oend (jcode-emacs--tool-card-output-end card))
         (header-end (jcode-emacs--tool-card-header-end card)))
    (when (and buf (buffer-live-p buf))
      (with-current-buffer buf
        (jcode-emacs--with-ui
          (let ((h (and header-end (marker-position header-end)))
                (s (and ostart (marker-position ostart)))
                (e (and oend (marker-position oend))))
            (when (and h s e)
              (let* ((preview-start (1+ h))
                     (old-output-len (- e s))
                     (entries
                      (jcode-emacs-tools--preview-entries
                       (jcode-emacs--tool-card-name card)
                       (or (jcode-emacs--tool-card-input-text card) ""))))
                (goto-char preview-start)
                (delete-region preview-start s)
                (dolist (entry entries)
                  (let ((kind (car entry))
                        (text (cdr entry)))
                    (insert (propertize "│ " 'face 'jcode-emacs-border-face))
                    (let ((line-start (point)))
                      (insert text)
                      (add-text-properties
                       line-start (point)
                       (list 'face (if (eq kind 'hidden)
                                       'jcode-emacs-idle-face
                                     'jcode-emacs-tool-face))))
                    (insert "\n")))
                (let ((preview-end (point)))
                  (when (> preview-end preview-start)
                    (jcode-emacs-tools--apply-diff-faces
                     preview-start preview-end)
                    (add-text-properties
                     preview-start preview-end
                     (list 'jcode-emacs-tool-card card)))
                  (set-marker ostart preview-end)
                  (set-marker oend (+ preview-end old-output-len)))))))))))

;;; Card creation and header updates

(defun jcode-emacs-tools--create-card (session call-id name)
  "Create and insert a tool card for CALL-ID and NAME in SESSION."
  (let ((buf (jcode-emacs--session-buffer session)))
    (with-current-buffer buf
      (jcode-emacs--with-ui
        (goto-char (point-max))
        (let ((start-pos (point)))
          (insert (jcode-emacs-tools--header-text name 'running 0))
          (let ((header-end (copy-marker (point) nil)))
            (insert "\n")
            (let ((output-start (copy-marker (point) nil))
                  (output-end (copy-marker (point) nil)))
              (insert "\n")
              (jcode-emacs--tool-card-create
               :call-id call-id :name name
               :start (copy-marker start-pos nil)
               :header-end header-end
               :output-start output-start
               :output-end output-end
               :status 'running
               :spinner-index 0
               :output-full ""
               :input-text ""))))))))

(defun jcode-emacs-tools--get-card (session call-id &optional name)
  "Return the tool card for CALL-ID on SESSION, creating it when absent.
NAME is used when creating the card (allows `tool_exec'/'tool_done'
without a preceding `tool_start')."
  (let* ((cards (jcode-emacs--session-tools session))
         (card (gethash call-id cards)))
    (or card
        (let ((new (jcode-emacs-tools--create-card session call-id (or name "tool"))))
          (puthash call-id new cards)
          (setf (jcode-emacs--session-tool-last-call-id session) call-id)
          new))))

(defun jcode-emacs-tools--running-card-p (session)
  "Return non-nil when SESSION has at least one running tool card."
  (let (found)
    (maphash (lambda (_call-id card)
               (when (and (jcode-emacs--tool-card-p card)
                          (eq (jcode-emacs--tool-card-status card) 'running))
                 (setq found t)))
             (jcode-emacs--session-tools session))
    found))

(defun jcode-emacs-tools--spinner-tick (session)
  "Advance spinner frames for SESSION's running cards; stop when none.
Also stop when SESSION's transcript buffer is dead or detached."
  (let ((buf (jcode-emacs--session-buffer session)))
    (cond
     ((not (and buf (buffer-live-p buf)))
      (jcode-emacs-tools-stop-spinner session))
     ((jcode-emacs-tools--running-card-p session)
      (maphash (lambda (_call-id card)
                 (when (eq (jcode-emacs--tool-card-status card) 'running)
                   (jcode-emacs-tools--bump-spinner session card)))
               (jcode-emacs--session-tools session)))
     (t (jcode-emacs-tools-stop-spinner session)))))

(defun jcode-emacs-tools--ensure-spinner-timer (session)
  "Start SESSION's spinner timer when a running card needs animation."
  (when (and (jcode-emacs-tools--running-card-p session)
             (not (jcode-emacs--session-tool-spinner-timer session)))
    (setf (jcode-emacs--session-tool-spinner-timer session)
          (run-with-timer 0.15 0.15 #'jcode-emacs-tools--spinner-tick session))))

(defun jcode-emacs-tools--update-header (session card)
  "Rewrite CARD's header line in SESSION's live buffer, if any."
  (let* ((buf (jcode-emacs--session-buffer session))
         (start (jcode-emacs--tool-card-start card))
         (header-end (jcode-emacs--tool-card-header-end card))
         (input (or (jcode-emacs--tool-card-input-text card) ""))
         (output (or (jcode-emacs--tool-card-output-full card) ""))
         (text (jcode-emacs-tools--header-text
               (jcode-emacs--tool-card-name card)
               (jcode-emacs--tool-card-status card)
               (jcode-emacs--tool-card-spinner-index card)
               (jcode-emacs-tools--summary input)
               (jcode-emacs-tools--diff-counts output)
               (jcode-emacs-tools--output-stats output)
               (jcode-emacs--tool-card-error card)
               (jcode-emacs-tools--card-fold-state card))))
    (when (and buf (buffer-live-p buf))
      (with-current-buffer buf
        (jcode-emacs--with-ui
          (let ((s (marker-position start))
                (e (marker-position header-end)))
            (when (and s e)
              (goto-char s)
              (delete-region s e)
              (insert text)
              (add-text-properties s (point)
                                   (list 'jcode-emacs-tool-card card
                                         'keymap jcode-emacs-render-fold-header-keymap))
              (set-marker header-end (point)))))))))

(defun jcode-emacs-tools--set-status (session card status &optional error)
  "Set CARD's STATUS/ERROR on SESSION and refresh its header."
  (setf (jcode-emacs--tool-card-status card) status
        (jcode-emacs--tool-card-error card) error
        (jcode-emacs--tool-card-spinner-index card)
        (1+ (or (jcode-emacs--tool-card-spinner-index card) 0)))
  (if (eq status 'running)
      (jcode-emacs-tools--ensure-spinner-timer session)
    (unless (jcode-emacs-tools--running-card-p session)
      (jcode-emacs-tools-stop-spinner session)))
  (jcode-emacs-tools--update-header session card))

(defun jcode-emacs-tools--bump-spinner (session card)
  "Advance CARD's spinner frame and refresh its header."
  (setf (jcode-emacs--tool-card-spinner-index card)
        (1+ (or (jcode-emacs--tool-card-spinner-index card) 0)))
  (jcode-emacs-tools--update-header session card))

;;; Input and output regions

(defun jcode-emacs-tools--append-input (session card delta)
  "Append DELTA to CARD's input text on SESSION.
The input is summarized in the card header (never rendered as a
separate body line or literal `input:' label)."
  (when (and (stringp delta) (not (string-empty-p delta)))
    (setf (jcode-emacs--tool-card-input-text card)
          (concat (or (jcode-emacs--tool-card-input-text card) "") delta))
    (jcode-emacs-tools--update-header session card)
    (jcode-emacs-tools--render-preview session card)))

(defun jcode-emacs-tools--insert-output (text)
  "Insert TEXT with a dim `│ ' prefix on every line.
Only the line body gets `jcode-emacs-tool-face'; each prefix keeps
`jcode-emacs-border-face'.  Returns the buffer end position."
  (when (and (stringp text) (not (string-empty-p text)))
    (let* ((prefix (propertize "│ " 'face 'jcode-emacs-border-face))
           (lines (split-string text "\n" nil))
           (count (length lines))
           (index 0))
      (while (< index count)
        (let ((line (nth index lines)))
          ;; A final empty split element represents a trailing newline;
          ;; do not append a dangling prefix for it.
          (unless (and (= index (1- count))
                       (string-empty-p line)
                       (string-suffix-p "\n" text))
            (insert prefix)
            (let ((start (point)))
              (insert line)
              (when (> (length line) 0)
                (add-text-properties start (point)
                                     '(face jcode-emacs-tool-face)))))
          (when (< index (1- count))
            (insert "\n")))
        (setq index (1+ index)))))
  (point))

(defun jcode-emacs-tools--render-output (session card)
  "Re-render CARD's output region on SESSION.
Apply truncation, default folding after `tool_done', diff faces and the
per-card user-expanded state."
  (let* ((buf (jcode-emacs--session-buffer session))
         (full (or (jcode-emacs--tool-card-output-full card) ""))
         (limit (if (boundp 'jcode-emacs-tool-output-limit)
                    jcode-emacs-tool-output-limit
                  8192))
         (over (and (numberp limit) (> (string-bytes full) limit)))
         (visible (if over
                      (substring full 0 (jcode-emacs-tools--prefix-bytes full limit))
                    full))
         (hidden (if over (substring full (length visible)) ""))
         (error-text (jcode-emacs--tool-card-error card))
         (expanded (jcode-emacs--tool-card-output-user-expanded card))
         (foldp (and (jcode-emacs--tool-card-output-done card)
                     (not (string-empty-p full))))
         (old-fold-state (jcode-emacs-tools--card-fold-state card))
         (ostart (jcode-emacs--tool-card-output-start card))
         (oend (jcode-emacs--tool-card-output-end card)))
    (with-current-buffer buf
      (dolist (overlay (list (jcode-emacs--tool-card-output-overlay card)
                             (jcode-emacs--tool-card-output-fold-overlay card)))
        (when overlay (delete-overlay overlay)))
      (setf (jcode-emacs--tool-card-output-overlay card) nil
            (jcode-emacs--tool-card-output-fold-overlay card) nil)
      (let ((s (marker-position ostart))
            (e (marker-position oend)))
        (jcode-emacs--with-ui
          (goto-char s)
          (delete-region s e)
          (jcode-emacs-tools--insert-output visible)
          (when over
            (let ((ind-start (point)))
              (insert (format "\n… output truncated: %d bytes hidden (TAB to expand)\n"
                              (string-bytes hidden)))
              (add-text-properties ind-start (point)
                                   '(face jcode-emacs-warning-face)))
            (let ((hstart (point)))
              (jcode-emacs-tools--insert-output hidden)
              (let ((ov (make-overlay hstart (point))))
                (overlay-put ov 'invisible (not expanded))
                (overlay-put ov 'jcode-emacs-fold t)
                (overlay-put ov 'jcode-emacs-tool-card card)
                (setf (jcode-emacs--tool-card-output-overlay card) ov))))
          (when foldp
            (let ((ov (make-overlay s (point))))
              (overlay-put ov 'invisible (not expanded))
              (overlay-put ov 'jcode-emacs-fold t)
              (overlay-put ov 'jcode-emacs-tool-card card)
              (setf (jcode-emacs--tool-card-output-fold-overlay card) ov)))
          (when (and error-text (not (string-empty-p error-text)))
            (let ((es (point)))
              (unless (or (= (point) s)
                          (eq (char-before (point)) ?\n))
                (insert "\n"))
              (add-text-properties es (point) '(face jcode-emacs-error-face))
              (let ((icon-start (point)))
                (insert (propertize "✗ " 'face 'jcode-emacs-error-icon-face))
                (setq es icon-start))
              (insert (format "error: %s" error-text))
              (add-text-properties es (point) '(face jcode-emacs-error-face))))
          (add-text-properties s (point)
                               (list 'jcode-emacs-tool-card card))
          (when (jcode-emacs-tools--diff-p full)
            (jcode-emacs-tools--apply-diff-faces s (point)))
          (set-marker ostart s)
          (set-marker oend (point))))
      (setf (jcode-emacs--tool-card-output-folded card) foldp)
      (unless (eq old-fold-state (jcode-emacs-tools--card-fold-state card))
        (jcode-emacs-tools--update-header session card)))))

(defun jcode-emacs-tools--append-output (session card text)
  "Append TEXT to CARD's output on SESSION and re-render it."
  (when (and (stringp text) (not (string-empty-p text)))
    (setf (jcode-emacs--tool-card-output-full card)
          (concat (or (jcode-emacs--tool-card-output-full card) "") text)))
  (jcode-emacs-tools--render-output session card))

(defun jcode-emacs-tools--card-overlays (card)
  "Return CARD's live fold overlays."
  (delq nil (list (jcode-emacs--tool-card-output-overlay card)
                  (jcode-emacs--tool-card-output-fold-overlay card))))

(defun jcode-emacs-tools--set-user-expanded (card value)
  "Set CARD's output user-expanded state to VALUE."
  (setf (jcode-emacs--tool-card-output-user-expanded card) value))

(defun jcode-emacs-tools--toggle-card (card &optional session)
  "Toggle all output folds for CARD and remember the user's choice.
Returns the new invisible state."
  (let* ((overlays (jcode-emacs-tools--card-overlays card))
         (overlay (car overlays)))
    (if (not overlay)
        (progn
          (message "此处没有可折叠内容；在折叠行上按 TAB")
          nil)
      (let ((new (not (overlay-get overlay 'invisible))))
        (dolist (ov overlays)
          (overlay-put ov 'invisible new))
        (jcode-emacs-tools--set-user-expanded card (not new))
        (let ((session (or session (jcode-emacs-session-current))))
          (when session
            (jcode-emacs-tools--update-header session card)))
        (message "%s" (if new "Folded" "Expanded"))
        new))))

(defun jcode-emacs-tools-expand-all-output (&optional session)
  "Expand all tool-output and reasoning folds on SESSION."
  (interactive)
  (let ((session (or session (jcode-emacs-session-current))))
    (unless session
      (user-error "jcode-emacs: no session for current buffer"))
    (let ((count (jcode-emacs-render-set-all-folds session nil)))
      (message "Expanded %d fold(s)" count)
      count)))

(defun jcode-emacs-tools-collapse-all-output (&optional session)
  "Collapse all tool-output and reasoning folds on SESSION."
  (interactive)
  (let ((session (or session (jcode-emacs-session-current))))
    (unless session
      (user-error "jcode-emacs: no session for current buffer"))
    (let ((count (jcode-emacs-render-set-all-folds session t)))
      (message "Collapsed %d fold(s)" count)
      count)))

;;; Event handlers

(defun jcode-emacs-tools--fallback-call-id (session call-id)
  "Resolve CALL-ID, falling back to the most recently started tool."
  ;; Defensive fallback for malformed frames: the bridge always supplies
  ;; `call_id' (translate.rs uses `event["id"]'), so this is only reached
  ;; when a frame is incomplete.
  (if (or (null call-id) (string-empty-p (format "%s" call-id)))
      (jcode-emacs--session-tool-last-call-id session)
    call-id))

(defun jcode-emacs-tools--history-input-text (input)
  "Return a summary input string for history tool INPUT, or nil."
  (cond
   ((stringp input) input)
   ((hash-table-p input)
    (condition-case nil
        (json-encode input)
      (error nil)))
   ((null input) nil)
   (t (format "%s" input))))

(defun jcode-emacs-tools-insert-history-card (session call-id name input content)
  "Append a completed, default-folded history card for SESSION.
CALL-ID is the stable history key, NAME is the tool name, INPUT is
summarized in the header, and CONTENT is the folded `│ ' body."
  (let* ((input-text (or (jcode-emacs-tools--history-input-text input) ""))
         (output (if (stringp content) content (format "%s" content)))
         (card (jcode-emacs-tools--get-card session call-id (or name "tool"))))
    (setf (jcode-emacs--tool-card-name card) (or name "tool")
          (jcode-emacs--tool-card-input-text card) input-text
          (jcode-emacs--tool-card-output-full card) output
          (jcode-emacs--tool-card-output-done card) t
          (jcode-emacs--tool-card-output-user-expanded card) nil)
    (jcode-emacs-tools--set-status session card 'done)
    (jcode-emacs-tools--render-preview session card)
    (jcode-emacs-tools--render-output session card)
    card))

(defun jcode-emacs-tools-handle-start (session frame)
  "Handle `tool_start' for SESSION."
  (let ((call-id (gethash "call_id" frame))
        (name (or (gethash "name" frame) "tool")))
    (when (and (stringp call-id) (not (string-empty-p call-id)))
      (let ((card (jcode-emacs-tools--get-card session call-id name)))
        (setf (jcode-emacs--tool-card-name card) name)
        (jcode-emacs-tools--set-status session card 'running)))))

(defun jcode-emacs-tools-handle-input-delta (session frame)
  "Handle `tool_input_delta' for SESSION."
  (let ((call-id (jcode-emacs-tools--fallback-call-id
                  session (gethash "call_id" frame)))
        (delta (gethash "delta" frame)))
    (when call-id
      (let ((card (jcode-emacs-tools--get-card session call-id)))
        (jcode-emacs-tools--append-input session card delta)
        (jcode-emacs-tools--bump-spinner session card)))))

(defun jcode-emacs-tools-handle-exec (session frame)
  "Handle `tool_exec' for SESSION."
  (let ((call-id (jcode-emacs-tools--fallback-call-id
                  session (gethash "call_id" frame)))
        (name (gethash "name" frame)))
    (when call-id
      (let ((card (jcode-emacs-tools--get-card session call-id name)))
        (when name
          (setf (jcode-emacs--tool-card-name card) name))
        (jcode-emacs-tools--set-status session card 'running)))))

(defun jcode-emacs-tools-handle-output-delta (session frame)
  "Handle `tool_output_delta' for SESSION."
  (let ((call-id (jcode-emacs-tools--fallback-call-id
                  session (gethash "call_id" frame)))
        (delta (gethash "delta" frame)))
    (when call-id
      (let ((card (jcode-emacs-tools--get-card session call-id)))
        (jcode-emacs-tools--append-output session card delta)
        (when (eq (jcode-emacs--tool-card-status card) 'running)
          (jcode-emacs-tools--bump-spinner session card))))))

(defun jcode-emacs-tools-handle-done (session frame)
  "Handle `tool_done' for SESSION."
  (let* ((call-id (jcode-emacs-tools--fallback-call-id
                   session (gethash "call_id" frame)))
         (name (gethash "name" frame))
         (output (gethash "output" frame))
         (error-text (gethash "error" frame)))
    (when call-id
      (let ((card (jcode-emacs-tools--get-card session call-id name)))
        (when name
          (setf (jcode-emacs--tool-card-name card) name))
        (when (and (stringp output) (not (string-empty-p output)))
          (setf (jcode-emacs--tool-card-output-full card)
                (concat (or (jcode-emacs--tool-card-output-full card) "") output)))
        (setf (jcode-emacs--tool-card-output-done card) t)
        (jcode-emacs-tools--set-status session card
                                       (if error-text 'error 'done)
                                       error-text)
        (jcode-emacs-tools--render-output session card)))))

;;; Cancel and soft interrupts

(defun jcode-emacs-session-cancel (session)
  "Send a `cancel' request for SESSION."
  (let ((conn (jcode-emacs--session-connection session)))
    (unless (jcode-emacs-session--connection-live-p conn)
      (error "jcode-emacs: no live connection for session %s"
             (jcode-emacs--session-id session)))
    (jcode-emacs-protocol-request
     conn "cancel"
     (list (cons "session_id" (jcode-emacs--session-id session)))
     (lambda (frame)
       (when (and (hash-table-p frame)
                  (equal (gethash "ev" frame) "error"))
         (jcode-emacs-render-insert-status
          session (format "cancel error: %s" (gethash "message" frame)) 'error)))
     10)))

(defun jcode-emacs-cancel (&optional session)
  "Cancel the active turn for SESSION (or the current buffer's session)."
  (interactive)
  (let ((session (or session (jcode-emacs-session-current))))
    (unless session
      (user-error "jcode-emacs: no session for current buffer"))
    (jcode-emacs-session-cancel session)
    (message "Cancel requested")))

(defun jcode-emacs-tools--next-soft-interrupt-id ()
  "Generate an opaque client id for a soft interrupt."
  (format "emacs-%d-%d"
          (emacs-pid)
          (setq jcode-emacs-tools--soft-interrupt-counter
                (1+ jcode-emacs-tools--soft-interrupt-counter))))

(defun jcode-emacs-tools--find-soft-interrupt (session client-id)
  "Return the pending soft interrupt entry for CLIENT-ID on SESSION."
  (cl-find-if (lambda (entry)
                (equal (plist-get entry :client-id) client-id))
              (jcode-emacs--session-soft-interrupts session)))

(defun jcode-emacs-tools--remove-soft-interrupt (session entry)
  "Remove soft interrupt ENTRY from SESSION and return it."
  (setf (jcode-emacs--session-soft-interrupts session)
        (delq entry (jcode-emacs--session-soft-interrupts session)))
  entry)

(defun jcode-emacs-session-soft-interrupt (session content &optional urgent)
  "Send CONTENT as a soft interrupt on SESSION.
Generates and records a `client_id' and inserts a queued preview bubble
that is settled by `soft_interrupt_injected' or retracted on cancel.
Returns the generated client id."
  (let ((conn (jcode-emacs--session-connection session)))
    (unless (jcode-emacs-session--connection-live-p conn)
      (error "jcode-emacs: no live connection for session %s"
             (jcode-emacs--session-id session)))
    (let* ((client-id (jcode-emacs-tools--next-soft-interrupt-id))
           (block (jcode-emacs-render-soft-interrupt-preview session content))
           (entry (list :client-id client-id :block block :content content))
           (params (list (cons "session_id" (jcode-emacs--session-id session))
                         (cons "content" content)
                         (cons "client_id" client-id))))
      (when urgent
        (setq params (append params (list (cons "urgent" t)))))
      (setf (jcode-emacs--session-soft-interrupts session)
            (append (jcode-emacs--session-soft-interrupts session) (list entry)))
      (setf (jcode-emacs--session-pending-soft-interrupts session)
            (1+ (or (jcode-emacs--session-pending-soft-interrupts session) 0)))
      (jcode-emacs-input-refresh-mode-line session)
      (jcode-emacs-protocol-request
       conn "soft_interrupt" params
       (lambda (frame)
         (when (and (hash-table-p frame)
                    (equal (gethash "ev" frame) "error"))
           (let ((pending (jcode-emacs-tools--find-soft-interrupt session client-id)))
             (when pending
               (let ((blk (plist-get pending :block)))
                 (jcode-emacs-tools--remove-soft-interrupt session pending)
                 (when blk
                   (jcode-emacs-render-retract-block session nil blk)))
               (setf (jcode-emacs--session-pending-soft-interrupts session)
                     (max 0 (1- (or (jcode-emacs--session-pending-soft-interrupts
                                     session) 1))))
               (jcode-emacs-input-refresh-mode-line session)))
           (jcode-emacs-render-insert-status
            session (format "soft_interrupt error: %s" (gethash "message" frame))
            'error)))
       10)
      client-id)))

(defun jcode-emacs-soft-interrupt (&optional session content urgent)
  "Send a soft interrupt for SESSION with CONTENT.
Interactively uses the input buffer draft when available, otherwise
prompts with `read-string'."
  (interactive)
  (let* ((session (or session (jcode-emacs-session-current)))
         (input-buffer (and session (jcode-emacs--session-input-buffer session))))
    (unless session
      (user-error "jcode-emacs: no session for current buffer"))
    (let* ((from-input (and (null content)
                            input-buffer
                            (buffer-live-p input-buffer)
                            (eq (current-buffer) input-buffer)))
           (text (or content
                     (and from-input
                          (with-current-buffer input-buffer
                            (jcode-emacs-input--current-text)))
                     (read-string "Soft interrupt: "))))
      (when (string-empty-p text)
        (user-error "jcode-emacs: empty soft interrupt"))
      (prog1 (jcode-emacs-session-soft-interrupt session text urgent)
        (when from-input
          (with-current-buffer input-buffer
            (let ((inhibit-read-only t))
              (erase-buffer))))))))

(defun jcode-emacs-tools-handle-soft-interrupt-injected (session frame)
  "Handle `soft_interrupt_injected' for SESSION.
Settles local pending previews whose `client_id' appears in the frame."
  (let* ((client-ids (append (gethash "client_ids" frame) nil))
         (display-role (gethash "display_role" frame))
         (settled 0))
    (dolist (cid client-ids)
      (let ((entry (jcode-emacs-tools--find-soft-interrupt session cid)))
        (when entry
          (let ((block (plist-get entry :block)))
            (when block
              (jcode-emacs-render--set-block-face
               session block
               (if (member display-role '("system" "background_task"))
                   'jcode-emacs-system-face
                 'jcode-emacs-user-face))
              (setf (jcode-emacs--block-queued block) nil)))
          (jcode-emacs-tools--remove-soft-interrupt session entry)
          (setq settled (1+ settled)))))
    (when (> settled 0)
      (setf (jcode-emacs--session-pending-soft-interrupts session)
            (max 0 (- (or (jcode-emacs--session-pending-soft-interrupts session) 0)
                      settled)))
      (jcode-emacs-input-refresh-mode-line session))))

(defun jcode-emacs-session-cancel-soft-interrupts (session &optional client-ids)
  "Send a `cancel_soft_interrupts' request for SESSION.
When CLIENT-IDS is non-nil, cancel only those queued soft interrupts;
otherwise clear the whole queue.  Returns the list of targeted ids.
Replies (`soft_interrupts_cancelled' or `ok') arrive as request
replies and retract the corresponding local previews."
  (let ((conn (jcode-emacs--session-connection session)))
    (unless (jcode-emacs-session--connection-live-p conn)
      (error "jcode-emacs: no live connection for session %s"
             (jcode-emacs--session-id session)))
    (let* ((ids (or client-ids
                    (mapcar (lambda (entry) (plist-get entry :client-id))
                            (jcode-emacs--session-soft-interrupts session))))
           (params (list (cons "session_id" (jcode-emacs--session-id session)))))
      (when client-ids
        (setq params (append params
                             (list (cons "client_ids" (vconcat client-ids))))))
      (jcode-emacs-protocol-request
       conn "cancel_soft_interrupts" params
       (lambda (frame)
         (when (hash-table-p frame)
           (let ((ev (gethash "ev" frame)))
             (cond
              ((equal ev "soft_interrupts_cancelled")
               (jcode-emacs-tools-handle-soft-interrupts-cancelled session frame))
              ((and (equal ev "ok") (null client-ids) ids)
               (let ((reply (make-hash-table :test 'equal)))
                 (puthash "cancelled" (vconcat ids) reply)
                 (puthash "not_queued" [] reply)
                 (jcode-emacs-tools-handle-soft-interrupts-cancelled session reply)))
              ((equal ev "error")
               (jcode-emacs-render-insert-status
                session
                (format "cancel_soft_interrupts error: %s"
                        (gethash "message" frame))
                'error))))))
       10)
      ids)))

(defun jcode-emacs-tools-handle-soft-interrupts-cancelled (session frame)
  "Handle `soft_interrupts_cancelled' for SESSION.
Retracts local pending previews for cancelled or not-queued ids."
  (let* ((ids (append (gethash "cancelled" frame) nil
                      (gethash "not_queued" frame) nil))
         (removed 0))
    (dolist (cid ids)
      (let ((entry (jcode-emacs-tools--find-soft-interrupt session cid)))
        (when entry
          (let ((block (plist-get entry :block)))
            (jcode-emacs-tools--remove-soft-interrupt session entry)
            (when block
              (jcode-emacs-render-retract-block session nil block))
            (setq removed (1+ removed))))))
    (when (> removed 0)
      (setf (jcode-emacs--session-pending-soft-interrupts session)
            (max 0 (- (or (jcode-emacs--session-pending-soft-interrupts session) 0)
                      removed)))
      (jcode-emacs-input-refresh-mode-line session))))

;;; Background tasks

(defun jcode-emacs-tools--render-tasks-buffer (session)
  "Render SESSION's active background tasks into `*jcode-tasks*'."
  (let ((tasks (jcode-emacs--session-background-tasks session))
        lines)
    (maphash (lambda (_task-id task)
               (push (format "%s — %s"
                             (or (plist-get task :label) "task")
                             (or (plist-get task :summary) ""))
                     lines))
             tasks)
    (setq lines (sort lines #'string<))
    (with-current-buffer (get-buffer-create "*jcode-tasks*")
      (let ((inhibit-read-only t))
        (erase-buffer)
        (dolist (line lines)
          (insert line "\n"))))))

(defun jcode-emacs-tools-handle-background-progress (session frame)
  "Handle `background_progress' for SESSION."
  (let ((task-id (gethash "task_id" frame))
        (tasks (jcode-emacs--session-background-tasks session)))
    (if (eq (gethash "done" frame) t)
        (remhash task-id tasks)
      (puthash task-id
               (list :label (gethash "label" frame)
                     :percent (gethash "percent" frame)
                     :summary (gethash "summary" frame))
               tasks))
    (jcode-emacs-tools--render-tasks-buffer session)
    (jcode-emacs-render-refresh-header session)))

(defun jcode-emacs-tools-background-summary (session)
  "Return a compact background-progress summary for SESSION, or nil."
  (let ((tasks (jcode-emacs--session-background-tasks session))
        summaries)
    (when tasks
      (maphash (lambda (_task-id task)
                 (let ((summary (or (plist-get task :summary)
                                    (plist-get task :label))))
                   (when summary (push summary summaries))))
               tasks))
    (when summaries
      (format "bg: %s" (mapconcat #'identity (sort summaries #'string<) " | ")))))

(defun jcode-emacs-tools-stop-spinner (session)
  "Stop SESSION's spinner timer, if any."
  (when (jcode-emacs--session-tool-spinner-timer session)
    (cancel-timer (jcode-emacs--session-tool-spinner-timer session))
    (setf (jcode-emacs--session-tool-spinner-timer session) nil)))

(provide 'jcode-emacs-tools)

;;; jcode-emacs-tools.el ends here
