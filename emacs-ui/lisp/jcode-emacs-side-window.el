;;; jcode-emacs-side-window.el --- controllable right side window -*- lexical-binding: t; -*-

;;; Commentary:

;; Controller for a right/left side window that can show the existing
;; side-panel or todo buffers, or an optional treemacs tree.  Treemacs
;; is detected at runtime and never becomes a hard dependency.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'jcode-emacs-session)
(require 'jcode-emacs-panels)

(declare-function treemacs "treemacs" (&optional arg))
(declare-function treemacs-get-local-window "treemacs" ())

(defcustom jcode-emacs-side-window-side 'right
  "Side used by `jcode-emacs-side-window-toggle' (`right' or `left')."
  :type '(choice (const right) (const left))
  :group 'jcode-emacs)

(defcustom jcode-emacs-side-window-width 36
  "Default side-window width in columns."
  :type 'integer
  :group 'jcode-emacs)

(defvar jcode-emacs-side-window-sources
  '((side-panel . jcode-emacs-side-window--source-side-panel)
    (todo . jcode-emacs-side-window--source-todo)
    (treemacs . jcode-emacs-side-window--source-treemacs))
  "Alist of (SOURCE . DISPLAY-FUNCTION) supported by the side window.
DISPLAY-FUNCTION receives the session and returns a buffer or window.")

(defun jcode-emacs-side-window--resolve-session (&optional session)
  "Resolve SESSION argument or the current session."
  (let ((resolved (cond
                   ((jcode-emacs--session-p session) session)
                   ((stringp session) (jcode-emacs-session-get session))
                   (t (jcode-emacs-session-current)))))
    (unless resolved
      (user-error "jcode-emacs: no current session; run M-x jcode-emacs first"))
    resolved))

(defun jcode-emacs-side-window--window ()
  "Return the jcode side window on the selected frame, if any.
Only windows marked with the `jcode-emacs-side-window' parameter are
claimed; side windows opened by other packages are left alone."
  (cl-find-if (lambda (win)
                (window-parameter win 'jcode-emacs-side-window))
              (window-list (selected-frame) 'nomini)))

(defun jcode-emacs-side-window--free-slot ()
  "Return an unused side-window slot on the configured side."
  (let ((used (mapcar (lambda (win)
                        (or (window-parameter win 'window-slot) 0))
                      (cl-remove-if-not
                       (lambda (win)
                         (eq (window-parameter win 'window-side)
                             jcode-emacs-side-window-side))
                       (window-list (selected-frame) 'nomini))))
        (slot 0))
    (while (member slot used)
      (setq slot (1+ slot)))
    slot))

(defun jcode-emacs-side-window--display-buffer (buf)
  "Display BUF in the configured side window and return its window.
Reuse the jcode-marked side window when present; otherwise create a new
side window in a free slot so foreign side windows are not replaced."
  (unless noninteractive
    (let ((win (jcode-emacs-side-window--window)))
      (unless (window-live-p win)
        (let ((slot (jcode-emacs-side-window--free-slot)))
          (setq win
                (display-buffer
                 buf
                 `((display-buffer-in-side-window)
                   (side . ,jcode-emacs-side-window-side)
                   (slot . ,slot)
                   (window-width . ,jcode-emacs-side-window-width))))))
      (when (window-live-p win)
        (unless (eq (window-buffer win) buf)
          (set-window-buffer win buf))
        (set-window-parameter win 'jcode-emacs-side-window t)
        (unless (= (window-total-width win) jcode-emacs-side-window-width)
          (ignore-errors
            (window-resize
             win (- jcode-emacs-side-window-width
                   (window-total-width win))
             t))))
      win)))

(defun jcode-emacs-side-window--show-source (session source)
  "Show SOURCE in the side window for SESSION."
  (let ((entry (assoc source jcode-emacs-side-window-sources)))
    (unless entry
      (user-error "jcode-emacs: unknown side-window source: %s" source))
    (let ((result (funcall (cdr entry) session)))
      (setf (jcode-emacs--session-side-window-source session) source
            (jcode-emacs--session-side-window-hidden session) nil)
      result)))

(defun jcode-emacs-side-window--source-side-panel (session)
  "Show the side-panel buffer for SESSION in the side window."
  (let ((buf (jcode-emacs-panels--render-side-panel
              (jcode-emacs--session-side-panel session))))
    (jcode-emacs-side-window--display-buffer buf)))

(defun jcode-emacs-side-window--source-todo (session)
  "Show the todo buffer for SESSION in the side window."
  (let ((buf (jcode-emacs-panels--render-todos
              (jcode-emacs--session-todos session))))
    (jcode-emacs-side-window--display-buffer buf)))

(defun jcode-emacs-side-window--source-treemacs (session)
  "Open treemacs in the side window, or signal a readable user-error."
  (unless (fboundp 'treemacs)
    (user-error "jcode-emacs: treemacs is not installed; install treemacs to use this side-window source"))
  ;; Load the autoloaded package so treemacs-position/width are bound
  ;; before we temporarily configure side and width.
  (ignore-errors (require 'treemacs nil t))
  (let ((old-side (and (boundp 'treemacs-position)
                       (symbol-value 'treemacs-position)))
        (old-width (and (boundp 'treemacs-width)
                        (symbol-value 'treemacs-width))))
    (unwind-protect
        (progn
          (when (boundp 'treemacs-position)
            (set 'treemacs-position jcode-emacs-side-window-side))
          (when (boundp 'treemacs-width)
            (set 'treemacs-width jcode-emacs-side-window-width))
          (funcall #'treemacs))
      (when (boundp 'treemacs-position)
        (set 'treemacs-position old-side))
      (when (boundp 'treemacs-width)
        (set 'treemacs-width old-width))))
  (let ((win (or (and (fboundp 'treemacs-get-local-window)
                      (ignore-errors (treemacs-get-local-window)))
                 (get-buffer-window "*Treemacs*" (selected-frame))
                 (get-buffer-window "*Treemacs*" t))))
    (when (window-live-p win)
      (set-window-parameter win 'jcode-emacs-side-window t)
      (ignore-errors
        (window-resize win (- jcode-emacs-side-window-width
                              (window-total-width win)) t))
      (with-current-buffer (window-buffer win)
        (setq-local jcode-emacs-side-window--session session)))
    win))

(defun jcode-emacs-side-window-auto-show (session buf)
  "Auto-display BUF for SESSION if the user has not hidden the side window.
Only applies while the active source is `side-panel' or unset."
  (let ((source (jcode-emacs--session-side-window-source session)))
    (when (and (not (jcode-emacs--session-side-window-hidden session))
               (or (null source) (eq source 'side-panel)))
      (unless (get-buffer-window buf)
        (jcode-emacs-side-window--display-buffer buf))
      (get-buffer-window buf))))

(defun jcode-emacs-side-window-toggle (&optional session)
  "Toggle SESSION's side window; hide it if visible, otherwise show it."
  (interactive)
  (let* ((session (jcode-emacs-side-window--resolve-session session))
         (win (jcode-emacs-side-window--window)))
    (if (window-live-p win)
        (condition-case err
            (progn
              (delete-window win)
              (setf (jcode-emacs--session-side-window-hidden session) t)
              nil)
          (error
           (message "jcode-emacs: cannot hide side window: %s"
                    (error-message-string err))
           nil))
      (setf (jcode-emacs--session-side-window-hidden session) nil)
      (jcode-emacs-side-window--show-source
       session
       (or (jcode-emacs--session-side-window-source session) 'side-panel)))))

(defun jcode-emacs-side-window--source-available-p (source)
  "Return non-nil when SOURCE can be displayed in this Emacs session."
  (pcase source
    ('treemacs (fboundp 'treemacs))
    (_ t)))

(defun jcode-emacs-side-window-cycle-source (&optional session)
  "Cycle SESSION's side-window content source and display it.
Unavailable sources (for example treemacs when not installed) are
skipped so cycling always wraps back to the first available source."
  (interactive)
  (let* ((session (jcode-emacs-side-window--resolve-session session))
         (sources (cl-remove-if-not
                   #'jcode-emacs-side-window--source-available-p
                   (mapcar #'car jcode-emacs-side-window-sources)))
         (current (or (jcode-emacs--session-side-window-source session)
                      (car sources)))
         (tail (member current sources))
         (next (if (and tail (cdr tail))
                   (cadr tail)
                 (car sources))))
    (unless next
      (user-error "jcode-emacs: no side-window sources configured"))
    (jcode-emacs-side-window--show-source session next)))

(defun jcode-emacs-side-window-treemacs (&optional session)
  "Open the treemacs content source in SESSION's side window."
  (interactive)
  (let ((session (jcode-emacs-side-window--resolve-session session)))
    (jcode-emacs-side-window--show-source session 'treemacs)))

(defun jcode-emacs-side-window-resize (&optional delta)
  "Adjust the side-window width by DELTA columns (default +4).
With a numeric prefix arg use its value (may be negative)."
  (interactive)
  (let* ((delta (or delta
                    (if current-prefix-arg
                        (prefix-numeric-value current-prefix-arg)
                      4)))
         (new-width (max 10 (min 200 (+ jcode-emacs-side-window-width
                                        delta))))
         (win (jcode-emacs-side-window--window)))
    (setq jcode-emacs-side-window-width new-width)
    (when (window-live-p win)
      (ignore-errors
        (window-resize win (- new-width (window-total-width win)) t)))
    new-width))

(provide 'jcode-emacs-side-window)

;;; jcode-emacs-side-window.el ends here
