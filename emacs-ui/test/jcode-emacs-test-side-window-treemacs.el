;;; jcode-emacs-test-side-window-treemacs.el --- treemacs popup integration ERT -*- lexical-binding: t; -*-

;;; Commentary:

;; Coverage for #29: jcode's treemacs file visit opens files in popup
;; windows without replacing transcript/input windows or stealing focus,
;; directory nodes delegate to treemacs, and treemacs-mode-map overrides
;; are installed while the treemacs side-window source is active and
;; restored after hiding or switching sources.  Uses stubs, never treemacs.

;;; Code:

(require 'ert)
(require 'cl-lib)
(require 'jcode-emacs)
(require 'jcode-emacs-test-m1-helpers)

(defvar jcode-emacs-test-treemacs--called nil
  "Flag set by the stub original treemacs commands.")

(defun jcode-emacs-test-treemacs--orig-ret (&optional _node)
  "Stub original RET command."
  (interactive)
  (setq jcode-emacs-test-treemacs--called 'ret))

(defun jcode-emacs-test-treemacs--orig-tab (&optional _node)
  "Stub original TAB command."
  (interactive)
  (setq jcode-emacs-test-treemacs--called 'tab))

(defun jcode-emacs-test-treemacs--orig-mouse (&optional _node)
  "Stub original mouse command."
  (interactive)
  (setq jcode-emacs-test-treemacs--called 'mouse))

(defun jcode-emacs-test-treemacs--cleanup-buffers (files)
  "Kill buffers visiting FILES and jcode side-window content buffers."
  (dolist (file files)
    (let ((buf (get-file-buffer file)))
      (when (buffer-live-p buf)
        (kill-buffer buf))))
  (dolist (name (list "*Treemacs*"
                      jcode-emacs-panels-side-panel-buffer-name
                      jcode-emacs-panels-todos-buffer-name))
    (let ((buf (get-buffer name)))
      (when (buffer-live-p buf)
        (kill-buffer buf)))))

(defun jcode-emacs-test-treemacs--stub-map ()
  "Return a stub `treemacs-mode-map' with distinct original commands."
  (let ((map (make-sparse-keymap)))
    (define-key map (kbd "RET") #'jcode-emacs-test-treemacs--orig-ret)
    (define-key map (kbd "TAB") #'jcode-emacs-test-treemacs--orig-tab)
    (define-key map (kbd "<mouse-1>") #'jcode-emacs-test-treemacs--orig-mouse)
    map))

(defun jcode-emacs-test-treemacs--show-session (ctx)
  "Show CTX's session with transcript/input windows and side window hidden."
  (let* ((session (jcode-emacs-test--ctx-session ctx))
         (chat (jcode-emacs--session-buffer session))
         (input (jcode-emacs--session-input-buffer session)))
    (setf (jcode-emacs--session-side-window-hidden session) t)
    (delete-other-windows)
    (jcode-emacs-sessions-show session)
    (list chat input)))

(ert-deftest jcode-emacs-test-side-window-treemacs-file-popup-preserves-session ()
  "Visiting a file opens a popup without replacing chat/input or stealing focus."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-tree-popup"))
         (file (make-temp-file "jcode-tree-file-" nil ".txt"))
         (config (current-window-configuration)))
    (unwind-protect
        (let ((noninteractive nil)
              (jcode-emacs-auto-info-windows nil))
          (write-region "hello tree\n" nil file nil 'quiet)
          (let* ((buffers (jcode-emacs-test-treemacs--show-session ctx))
                 (chat (nth 0 buffers))
                 (input (nth 1 buffers))
                 (chat-win (get-buffer-window chat))
                 (input-win (get-buffer-window input))
                 (selected (selected-window))
                 (file-buf (jcode-emacs-side-window-treemacs-visit file))
                 (file-win (get-buffer-window file-buf)))
            (should file-win)
            (should (not (eq file-win chat-win)))
            (should (not (eq file-win input-win)))
            (should (eq (window-buffer chat-win) chat))
            (should (eq (window-buffer input-win) input))
            (should (eq (selected-window) selected))))
      (jcode-emacs-side-window-treemacs--deactivate)
      (set-window-configuration config)
      (jcode-emacs-test-treemacs--cleanup-buffers (list file))
      (ignore-errors (delete-file file))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-side-window-treemacs-file-reuses-window ()
  "Visiting the same file again reuses its popup window."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-tree-reuse"))
         (file (make-temp-file "jcode-tree-reuse-" nil ".txt"))
         (config (current-window-configuration)))
    (unwind-protect
        (let ((noninteractive nil)
              (jcode-emacs-auto-info-windows nil))
          (write-region "reuse\n" nil file nil 'quiet)
          (jcode-emacs-test-treemacs--show-session ctx)
          (let* ((buf1 (jcode-emacs-side-window-treemacs-visit file))
                 (win1 (get-buffer-window buf1))
                 (count1 (length (window-list)))
                 (buf2 (jcode-emacs-side-window-treemacs-visit file))
                 (win2 (get-buffer-window buf2)))
            (should (eq buf1 buf2))
            (should (eq win1 win2))
            (should (= (length (window-list)) count1))))
      (jcode-emacs-side-window-treemacs--deactivate)
      (set-window-configuration config)
      (jcode-emacs-test-treemacs--cleanup-buffers (list file))
      (ignore-errors (delete-file file))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-side-window-treemacs-popup-quit-window-closes ()
  "`quit-window' closes the file popup and leaves transcript/input intact."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-tree-quit"))
         (file (make-temp-file "jcode-tree-quit-" nil ".txt"))
         (config (current-window-configuration)))
    (unwind-protect
        (let ((noninteractive nil)
              (jcode-emacs-auto-info-windows nil))
          (write-region "quit me\n" nil file nil 'quiet)
          (let* ((buffers (jcode-emacs-test-treemacs--show-session ctx))
                 (chat (nth 0 buffers))
                 (input (nth 1 buffers))
                 (chat-win (get-buffer-window chat))
                 (input-win (get-buffer-window input))
                 (before (length (window-list)))
                 (file-buf (jcode-emacs-side-window-treemacs-visit file))
                 (file-win (get-buffer-window file-buf))
                 (after-open (length (window-list))))
            (should (= after-open (1+ before)))
            (should file-win)
            (quit-window nil file-win)
            (should-not (get-buffer-window file-buf))
            (should (= (length (window-list)) before))
            (should (eq (window-buffer chat-win) chat))
            (should (eq (window-buffer input-win) input))
            ;; Re-opening the same file after quit still opens exactly
            ;; one popup window instead of stacking a second one.
            (let ((file-buf2 (jcode-emacs-side-window-treemacs-visit file)))
              (should (eq file-buf2 file-buf))
              (should (= (length (window-list)) after-open))
              (should (get-buffer-window file-buf2)))))
      (jcode-emacs-side-window-treemacs--deactivate)
      (set-window-configuration config)
      (jcode-emacs-test-treemacs--cleanup-buffers (list file))
      (ignore-errors (delete-file file))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-side-window-treemacs-directory-delegates ()
  "Directory nodes delegate to the original treemacs command, not popup."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-tree-dir"))
         (dir (make-temp-file "jcode-tree-dir-" t))
         (map (jcode-emacs-test-treemacs--stub-map))
         (treemacs-mode-map map)
         (jcode-emacs-test-treemacs--called nil)
         (jcode-emacs-side-window-treemacs--active nil)
         (jcode-emacs-side-window-treemacs--saved-bindings nil)
         (jcode-emacs-side-window-treemacs--saved-map nil)
         (config (current-window-configuration)))
    (unwind-protect
        (let ((noninteractive nil)
              (jcode-emacs-auto-info-windows nil))
          (jcode-emacs-side-window-treemacs--deactivate)
          (jcode-emacs-side-window-treemacs--activate)
          (let ((before (length (window-list))))
            (jcode-emacs-side-window-treemacs-visit dir)
            (should (eq jcode-emacs-test-treemacs--called 'ret))
            (should (= (length (window-list)) before))))
      (jcode-emacs-side-window-treemacs--deactivate)
      (set-window-configuration config)
      (ignore-errors (delete-directory dir t))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-side-window-treemacs-keymap-takeover-and-restore ()
  "Treemacs keymap overrides apply while active and restore on exit/switch."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-tree-keys"))
         (session (jcode-emacs-test--ctx-session ctx))
         (map (jcode-emacs-test-treemacs--stub-map))
         (treemacs-mode-map map)
         (jcode-emacs-test-treemacs--called nil)
         (jcode-emacs-side-window-treemacs--active nil)
         (jcode-emacs-side-window-treemacs--saved-bindings nil)
         (jcode-emacs-side-window-treemacs--saved-map nil)
         (jcode-emacs-side-window-width 30)
         (jcode-emacs-side-window-side 'right)
         (config (current-window-configuration))
         (orig-fboundp (symbol-function 'fboundp)))
    (unwind-protect
        (let ((noninteractive nil)
              (jcode-emacs-auto-info-windows nil))
          (cl-letf (((symbol-function 'fboundp)
                     (lambda (sym)
                       (if (eq sym 'treemacs)
                           t
                         (funcall orig-fboundp sym))))
                    ((symbol-function 'treemacs)
                     (lambda (&optional _arg)
                       (jcode-emacs-side-window--display-buffer
                        (get-buffer-create "*Treemacs*")))))
            (jcode-emacs-side-window-treemacs--deactivate)
            (delete-other-windows)
            ;; Activate via treemacs source.
            (let ((win (jcode-emacs-side-window--show-source session 'treemacs)))
              (should (window-live-p win)))
            (dolist (key (list (kbd "RET") (kbd "TAB") (kbd "<mouse-1>")))
              (should (eq (lookup-key map key)
                          #'jcode-emacs-side-window-treemacs-visit)))
            ;; Switch source away -> original bindings restored.
            (jcode-emacs-side-window--show-source session 'side-panel)
            (should (eq (lookup-key map (kbd "RET"))
                        #'jcode-emacs-test-treemacs--orig-ret))
            (should (eq (lookup-key map (kbd "TAB"))
                        #'jcode-emacs-test-treemacs--orig-tab))
            (should (eq (lookup-key map (kbd "<mouse-1>"))
                        #'jcode-emacs-test-treemacs--orig-mouse))
            ;; Reactivate then hide the side window -> restored again.
            (jcode-emacs-side-window--show-source session 'treemacs)
            (should (eq (lookup-key map (kbd "RET"))
                        #'jcode-emacs-side-window-treemacs-visit))
            (jcode-emacs-side-window-toggle session)
            (should (eq (lookup-key map (kbd "RET"))
                        #'jcode-emacs-test-treemacs--orig-ret))))
      (jcode-emacs-side-window-treemacs--deactivate)
      (set-window-configuration config)
      (jcode-emacs-test-treemacs--cleanup-buffers nil)
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-side-window-treemacs-missing-keeps-user-error ()
  "Missing treemacs still gives the readable user-error."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-tree-missing"))
         (session (jcode-emacs-test--ctx-session ctx))
         (orig-fboundp (symbol-function 'fboundp)))
    (unwind-protect
        (cl-letf (((symbol-function 'fboundp)
                   (lambda (sym)
                     (and (not (eq sym 'treemacs))
                          (funcall orig-fboundp sym)))))
          (let ((err (should-error (jcode-emacs-side-window-treemacs session)
                                   :type 'user-error)))
            (should (string-match-p "treemacs is not installed"
                                    (error-message-string err)))))
      (jcode-emacs-test--cleanup ctx))))

(provide 'jcode-emacs-test-side-window-treemacs)

;;; jcode-emacs-test-side-window-treemacs.el ends here
