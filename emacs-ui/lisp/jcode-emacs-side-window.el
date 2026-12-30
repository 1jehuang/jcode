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
(declare-function treemacs-node-at-point "treemacs" ())
(declare-function treemacs-visit-node-in-most-recently-used-window "treemacs"
                  (&optional no-split node))
(declare-function treemacs-toggle-node "treemacs" (&optional node))
(declare-function treemacs--node-path "treemacs" (node))
(declare-function treemacs-node-buffer-and-path "treemacs" (node))
(declare-function treemacs-file-node-path "treemacs" (node))
(declare-function treemacs-file-node-p "treemacs" (node))
(declare-function treemacs-dir-node-path "treemacs" (node))
(declare-function treemacs-dir-node-p "treemacs" (node))

(defvar treemacs-mode-map nil
  "Keymap used by treemacs; defined by treemacs when available.")
;; Keep the variable void unless treemacs has already defined it, so a
;; later treemacs load still installs its own keymap while lexical-binding
;; callers (tests included) can dynamically bind `treemacs-mode-map'.
(unless treemacs-mode-map
  (makunbound 'treemacs-mode-map))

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

(defconst jcode-emacs-side-window-treemacs--keys
  (list (kbd "RET") (kbd "TAB") (kbd "<mouse-1>"))
  "Treemacs keys overridden while jcode's treemacs side window is active.")

(defvar jcode-emacs-side-window-treemacs--active nil
  "Non-nil while jcode's treemacs side-window source is active.")

(defvar jcode-emacs-side-window-treemacs--saved-bindings nil
  "Saved original bindings for keys overridden in `treemacs-mode-map'.")

(defvar jcode-emacs-side-window-treemacs--saved-map nil
  "The `treemacs-mode-map' object whose bindings are overridden.")

(defun jcode-emacs-side-window-treemacs--keymap ()
  "Return `treemacs-mode-map' when treemacs has defined it, else nil."
  (and (boundp 'treemacs-mode-map)
       (let ((map (symbol-value 'treemacs-mode-map)))
         (and (keymapp map) map))))

(defun jcode-emacs-side-window-treemacs--install-keys ()
  "Install jcode file-open overrides on `treemacs-mode-map' if active."
  (when jcode-emacs-side-window-treemacs--active
    (let ((map (jcode-emacs-side-window-treemacs--keymap)))
      (when (and map (null jcode-emacs-side-window-treemacs--saved-bindings))
        (setq jcode-emacs-side-window-treemacs--saved-map map
              jcode-emacs-side-window-treemacs--saved-bindings
              (mapcar (lambda (key) (cons key (lookup-key map key)))
                      jcode-emacs-side-window-treemacs--keys))
        (dolist (key jcode-emacs-side-window-treemacs--keys)
          (define-key map key #'jcode-emacs-side-window-treemacs-visit))
        t))))

(defun jcode-emacs-side-window-treemacs--activate ()
  "Activate jcode's treemacs keymap overrides."
  (setq jcode-emacs-side-window-treemacs--active t)
  (jcode-emacs-side-window-treemacs--install-keys))

(defun jcode-emacs-side-window-treemacs--deactivate ()
  "Restore original `treemacs-mode-map' bindings and deactivate overrides."
  (when jcode-emacs-side-window-treemacs--active
    (let ((map (or (jcode-emacs-side-window-treemacs--keymap)
                   jcode-emacs-side-window-treemacs--saved-map)))
      (when (and map jcode-emacs-side-window-treemacs--saved-bindings)
        (dolist (pair jcode-emacs-side-window-treemacs--saved-bindings)
          (define-key map (car pair) (cdr pair)))))
    (setq jcode-emacs-side-window-treemacs--active nil
          jcode-emacs-side-window-treemacs--saved-bindings nil
          jcode-emacs-side-window-treemacs--saved-map nil))
  nil)

(with-eval-after-load 'treemacs
  (when (and (boundp 'jcode-emacs-side-window-treemacs--active)
             jcode-emacs-side-window-treemacs--active)
    (jcode-emacs-side-window-treemacs--install-keys)))

(defun jcode-emacs-side-window-treemacs--pop-up-buffer (buf)
  "Show BUF in a popup window without replacing session windows.
Reuse an existing window for BUF.  Do not select the popup window;
signal only a message when the frame is too small to split."
  (let ((existing (get-buffer-window buf)))
    (if (window-live-p existing)
        existing
      (let* ((selected (selected-window))
             (min-height (max 1 window-min-height))
             (candidates
              (cl-remove-if-not
               (lambda (win)
                 (and (not (eq win selected))
                      (not (window-minibuffer-p win))
                      (not (window-parameter win 'window-side))
                      (>= (window-total-height win) (* 2 min-height))))
               (window-list (selected-frame) 'nomini)))
             (sorted (sort candidates
                           (lambda (a b)
                             (> (* (window-total-height a)
                                   (window-total-width a))
                                (* (window-total-height b)
                                   (window-total-width b))))))
             (target (or (car sorted)
                         (and (not (window-parameter selected 'window-side))
                              (not (window-minibuffer-p selected))
                              (>= (window-total-height selected)
                                  (* 2 min-height))
                              selected))))
        (if (not target)
            (progn
              (message "jcode-emacs: frame too small to open file window")
              nil)
            (let ((new (condition-case err
                           (split-window target nil 'below)
                         (error
                          (message "jcode-emacs: cannot open file window: %s"
                                   (error-message-string err))
                           nil))))
              (when (window-live-p new)
                (set-window-buffer new buf)
                ;; Mirror `display-buffer-pop-up-window': no previous
                ;; buffer history and a `quit-restore' descriptor so
                ;; `quit-window'/`q' deletes this window instead of
                ;; replacing it with a duplicate transcript buffer.
                (set-window-prev-buffers new nil)
                (set-window-next-buffers new nil)
                (set-window-parameter new 'quit-restore
                                      (list 'window 'window selected buf)))
              (when (window-live-p new) new)))))))

(defun jcode-emacs-side-window-treemacs--node-path (node)
  "Extract the filesystem path from treemacs NODE, or nil."
  (cond
   ((stringp node) node)
   ((null node) nil)
   (t
    (or (and (fboundp 'treemacs--node-path)
             (ignore-errors (treemacs--node-path node)))
        (and (fboundp 'treemacs-file-node-path)
             (ignore-errors (treemacs-file-node-path node)))
        (and (fboundp 'treemacs-dir-node-path)
             (ignore-errors (treemacs-dir-node-path node)))
        (and (fboundp 'treemacs-node-buffer-and-path)
             (let ((bp (ignore-errors (treemacs-node-buffer-and-path node))))
               (cond ((stringp bp) bp)
                     ((and (consp bp) (stringp (cdr bp))) (cdr bp))
                     (t nil))))
        (and (stringp node) node)))))

(defun jcode-emacs-side-window-treemacs--directory-node-p (node path)
  "Return non-nil when treemacs NODE (or PATH) names a directory."
  (cond
   ((and (not (stringp node))
         (fboundp 'treemacs-dir-node-p)
         (ignore-errors (treemacs-dir-node-p node)))
    t)
   ((and (not (stringp node))
         (fboundp 'treemacs-file-node-p)
         (ignore-errors (treemacs-file-node-p node)))
    nil)
   (t (and (stringp path) (file-directory-p path)))))

(defun jcode-emacs-side-window-treemacs--original-command ()
  "Return the original treemacs command to use for directory nodes."
  (or (cdr (assoc (kbd "RET")
                  jcode-emacs-side-window-treemacs--saved-bindings))
      (cdr (assoc (kbd "TAB")
                  jcode-emacs-side-window-treemacs--saved-bindings))
      (and (fboundp 'treemacs-visit-node-in-most-recently-used-window)
           'treemacs-visit-node-in-most-recently-used-window)
      (and (fboundp 'treemacs-toggle-node)
           'treemacs-toggle-node)))

(defun jcode-emacs-side-window-treemacs--visit-directory (node)
  "Delegate directory treemacs NODE to treemacs's original behavior."
  (let ((cmd (jcode-emacs-side-window-treemacs--original-command)))
    (when (and cmd
               (or (and (symbolp cmd) (fboundp cmd))
                   (functionp cmd)))
      (condition-case nil
          (call-interactively cmd)
        (error
         (condition-case nil
             (funcall cmd)
           (wrong-number-of-arguments
            (ignore-errors (funcall cmd node)))))))))

(defun jcode-emacs-side-window-treemacs--node-at-event (event)
  "Return the treemacs node at mouse EVENT, or nil."
  (when (and (consp event)
             (fboundp 'treemacs-node-at-point))
    (condition-case nil
        (let* ((posn (event-start event))
               (win (posn-window posn))
               (pos (posn-point posn)))
          (when (and (windowp win)
                     (or (integerp pos) (markerp pos)))
            (with-current-buffer (window-buffer win)
              (save-excursion
                (goto-char pos)
                (treemacs-node-at-point)))))
      (error nil))))

(defun jcode-emacs-side-window-treemacs--resolve-node (node)
  "Resolve NODE (node/event/path/nil) to a treemacs node or path."
  (cond
   (node node)
   ((and (boundp 'last-input-event)
         (consp last-input-event)
         (eq (car last-input-event) 'mouse-1))
    (jcode-emacs-side-window-treemacs--node-at-event last-input-event))
   ((fboundp 'treemacs-node-at-point)
    (ignore-errors (treemacs-node-at-point)))
   (t nil)))

(defun jcode-emacs-side-window-treemacs-visit (&optional node)
  "Visit treemacs NODE.
File nodes open in a popup window without replacing the transcript or
input windows and without changing `selected-window'.  Directory nodes
keep treemacs's original behavior.  NODE may also be a path string, or
nil to use the node at point."
  (interactive)
  (let* ((resolved (jcode-emacs-side-window-treemacs--resolve-node node))
         (path (jcode-emacs-side-window-treemacs--node-path resolved)))
    (cond
     ((not (and (stringp path) (not (string-empty-p path))))
      nil)
     ((jcode-emacs-side-window-treemacs--directory-node-p resolved path)
      (jcode-emacs-side-window-treemacs--visit-directory resolved))
     (t
      (let ((buf (find-file-noselect path)))
        (jcode-emacs-side-window-treemacs--pop-up-buffer buf)
        buf)))))

(defun jcode-emacs-side-window--show-source (session source)
  "Show SOURCE in the side window for SESSION."
  (let ((entry (assoc source jcode-emacs-side-window-sources)))
    (unless entry
      (user-error "jcode-emacs: unknown side-window source: %s" source))
    (let ((result (funcall (cdr entry) session)))
      (setf (jcode-emacs--session-side-window-source session) source
            (jcode-emacs--session-side-window-hidden session) nil)
      (if (eq source 'treemacs)
          (jcode-emacs-side-window-treemacs--activate)
        (jcode-emacs-side-window-treemacs--deactivate))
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
              (jcode-emacs-side-window-treemacs--deactivate)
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
