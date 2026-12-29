;;; jcode-emacs-test-side-window.el --- side-window controller ERT tests -*- lexical-binding: t; -*-

;;; Commentary:

;; Coverage for the controllable side window: toggle/width, source
;; cycling, side_panel_state hidden behavior, and optional treemacs
;; integration (missing and mocked-installed paths).

;;; Code:

(require 'ert)
(require 'cl-lib)
(require 'jcode-emacs)
(require 'jcode-emacs-test-m1-helpers)

(defun jcode-emacs-test-side-window--ht (&rest kvs)
  "Build a string-keyed hash table from KVS."
  (let ((h (make-hash-table :test 'equal)))
    (while kvs
      (puthash (pop kvs) (pop kvs) h))
    h))

(defun jcode-emacs-test-side-window--cleanup-buffers ()
  "Kill side-window content buffers if present."
  (dolist (name (list jcode-emacs-panels-side-panel-buffer-name
                      jcode-emacs-panels-todos-buffer-name
                      "*Treemacs*"))
    (let ((buf (get-buffer name)))
      (when (buffer-live-p buf)
        (kill-buffer buf)))))

(ert-deftest jcode-emacs-test-side-window-toggle-and-width ()
  "Toggle shows/hides the configured-width side window and resets hidden."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-side-toggle"))
         (session (jcode-emacs-test--ctx-session ctx))
         (jcode-emacs-side-window-width 30)
         (jcode-emacs-side-window-side 'right)
         (config (current-window-configuration)))
    (unwind-protect
        (let ((noninteractive nil))
          (delete-other-windows)
          (let ((win (jcode-emacs-side-window-toggle session)))
            (should (window-live-p win))
            (should (eq (window-parameter win 'window-side) 'right))
            (should (equal (buffer-name (window-buffer win))
                           jcode-emacs-panels-side-panel-buffer-name))
            (should (= (window-total-width win) 30))
            (should (eq (jcode-emacs--session-side-window-source session)
                        'side-panel))
            (should-not (jcode-emacs--session-side-window-hidden session)))
          (should-not (jcode-emacs-side-window-toggle session))
          (should-not (jcode-emacs-side-window--window))
          (should (jcode-emacs--session-side-window-hidden session))
          (let ((win (jcode-emacs-side-window-toggle session)))
            (should (window-live-p win))
            (should-not (jcode-emacs--session-side-window-hidden session))))
      (set-window-configuration config)
      (jcode-emacs-test-side-window--cleanup-buffers)
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-side-window-cycle-source ()
  "Cycle-source switches between side-panel and todo buffers."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-side-cycle"))
         (session (jcode-emacs-test--ctx-session ctx))
         (jcode-emacs-side-window-sources
          (list (cons 'side-panel #'jcode-emacs-side-window--source-side-panel)
                (cons 'todo #'jcode-emacs-side-window--source-todo)))
         (jcode-emacs-side-window-width 30)
         (config (current-window-configuration)))
    (unwind-protect
        (let ((noninteractive nil))
          (delete-other-windows)
          (jcode-emacs-side-window-toggle session)
          (jcode-emacs-side-window-cycle-source session)
          (should (eq (jcode-emacs--session-side-window-source session) 'todo))
          (let ((win (jcode-emacs-side-window--window)))
            (should win)
            (should (equal (buffer-name (window-buffer win))
                           jcode-emacs-panels-todos-buffer-name)))
          (jcode-emacs-side-window-cycle-source session)
          (should (eq (jcode-emacs--session-side-window-source session)
                      'side-panel))
          (let ((win (jcode-emacs-side-window--window)))
            (should win)
            (should (equal (buffer-name (window-buffer win))
                           jcode-emacs-panels-side-panel-buffer-name))))
      (set-window-configuration config)
      (jcode-emacs-test-side-window--cleanup-buffers)
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-side-window-resize ()
  "Resize adjusts the width variable and the live side window."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-side-resize"))
         (session (jcode-emacs-test--ctx-session ctx))
         (jcode-emacs-side-window-width 30)
         (config (current-window-configuration)))
    (unwind-protect
        (let ((noninteractive nil))
          (delete-other-windows)
          (let ((win (jcode-emacs-side-window-toggle session)))
            (should (= (window-total-width win) 30))
            (should (= (jcode-emacs-side-window-resize 4) 34))
            (should (= jcode-emacs-side-window-width 34))
            (should (= (window-total-width (jcode-emacs-side-window--window)) 34))
            (should (= (jcode-emacs-side-window-resize -10) 24))
            (should (= (window-total-width (jcode-emacs-side-window--window)) 24))))
      (set-window-configuration config)
      (jcode-emacs-test-side-window--cleanup-buffers)
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-side-window-treemacs-missing ()
  "Missing treemacs gives a readable user-error, not a backtrace."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-side-notree"))
         (session (jcode-emacs-test--ctx-session ctx))
         (orig (symbol-function 'fboundp)))
    (unwind-protect
        (cl-letf (((symbol-function 'fboundp)
                   (lambda (sym)
                     (and (not (eq sym 'treemacs))
                          (funcall orig sym)))))
          (let ((err (should-error (jcode-emacs-side-window-treemacs session)
                                   :type 'user-error)))
            (should (string-match-p "treemacs is not installed"
                                    (error-message-string err)))))
      (jcode-emacs-test-side-window--cleanup-buffers)
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-side-window-treemacs-installed ()
  "Installed treemacs opens its buffer in the configured side window."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-side-tree"))
         (session (jcode-emacs-test--ctx-session ctx))
         (jcode-emacs-side-window-width 30)
         (config (current-window-configuration))
         (orig (symbol-function 'fboundp)))
    (unwind-protect
        (let ((noninteractive nil))
          (delete-other-windows)
          (cl-letf (((symbol-function 'fboundp)
                     (lambda (sym)
                       (if (eq sym 'treemacs)
                           t
                         (funcall orig sym))))
                    ((symbol-function 'treemacs)
                     (lambda (&optional _arg)
                       (jcode-emacs-side-window--display-buffer
                        (get-buffer-create "*Treemacs*")))))
            (let ((win (jcode-emacs-side-window-treemacs session)))
              (should (window-live-p win))
              (should (eq (window-parameter win 'window-side) 'right))
              (should (equal (buffer-name (window-buffer win)) "*Treemacs*"))
              (should (eq (jcode-emacs--session-side-window-source session)
                          'treemacs)))))
      (set-window-configuration config)
      (jcode-emacs-test-side-window--cleanup-buffers)
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-side-window-panel-state-respects-hidden ()
  "side_panel_state updates content but does not pop up after hide."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-side-hidden"))
         (session (jcode-emacs-test--ctx-session ctx))
         (config (current-window-configuration)))
    (unwind-protect
        (let ((noninteractive nil))
          (delete-other-windows)
          (setf (jcode-emacs--session-side-window-hidden session) t)
          (jcode-emacs-panels-handle-side-panel-state
           session
           (jcode-emacs-test-side-window--ht
            "snapshot"
            (jcode-emacs-test-side-window--ht
             "focused_page_id" "p1"
             "pages" (list (jcode-emacs-test-side-window--ht
                            "id" "p1" "title" "Doc" "content" "hello")))))
          (should-not (jcode-emacs-side-window--window))
          (let ((buf (get-buffer jcode-emacs-panels-side-panel-buffer-name)))
            (should (buffer-live-p buf))
            (with-current-buffer buf
              (should (string-match-p "Doc" (buffer-string)))
              (should (string-match-p "hello" (buffer-string)))))
          ;; Toggling explicitly shows the updated content again.
          (let ((win (jcode-emacs-side-window-toggle session)))
            (should (window-live-p win))
            (with-current-buffer (window-buffer win)
              (should (string-match-p "Doc" (buffer-string))))))
      (set-window-configuration config)
      (jcode-emacs-test-side-window--cleanup-buffers)
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-side-window-keybindings ()
  "Side-window commands are bound under the C-c j map."
  (should (eq (lookup-key jcode-emacs-command-map (kbd "S"))
              'jcode-emacs-side-window-toggle))
  (should (eq (lookup-key jcode-emacs-command-map (kbd "C"))
              'jcode-emacs-side-window-cycle-source))
  (should (eq (lookup-key jcode-emacs-command-map (kbd "+"))
              'jcode-emacs-side-window-resize))
  (should (eq (lookup-key jcode-emacs-command-map (kbd "T"))
              'jcode-emacs-side-window-treemacs)))

(provide 'jcode-emacs-test-side-window)

;;; jcode-emacs-test-side-window.el ends here
