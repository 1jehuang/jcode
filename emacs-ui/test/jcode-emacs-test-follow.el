;;; jcode-emacs-test-follow.el --- auto-follow window ERT tests -*- lexical-binding: t; -*-

;;; Commentary:

;; Coverage for #18: transcript windows at the bottom follow new output,
;; history-window views stay put and pause the follow flag, C-c j b
;; resumes, dual windows are independent, and isearch/active regions do
;; not get dragged to the bottom.

;;; Code:

(require 'ert)
(require 'cl-lib)
(require 'jcode-emacs)
(require 'jcode-emacs-test-m1-helpers)

(defun jcode-emacs-test-follow--chat-buffer (ctx)
  "Return CTX's transcript buffer."
  (jcode-emacs--session-buffer (jcode-emacs-test--ctx-session ctx)))

(defun jcode-emacs-test-follow--fill (session)
  "Insert enough lines in SESSION to make history scrolling meaningful."
  (jcode-emacs-render-user-message
   session (mapconcat (lambda (i) (format "line %02d" i))
                      (number-sequence 1 40) "\n")))

(defun jcode-emacs-test-follow--bottom (window)
  "Show WINDOW's buffer end in WINDOW."
  (with-selected-window window
    (goto-char (point-max))
    (set-window-point window (point-max))
    (recenter -1)))

(defun jcode-emacs-test-follow--history (window)
  "Move WINDOW's view to the beginning of its buffer."
  (set-window-start window 1)
  (set-window-point window 1))

(defun jcode-emacs-test-follow--show (buffer)
  "Show BUFFER in the selected window and return that window."
  (set-window-buffer (selected-window) buffer)
  (select-window (selected-window))
  (set-buffer buffer)
  (selected-window))

(ert-deftest jcode-emacs-test-follow-at-bottom ()
  "A bottom window follows new output to point-max."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-follow-bottom"))
         (session (jcode-emacs-test--ctx-session ctx))
         (buffer (jcode-emacs-test-follow--chat-buffer ctx))
         (config (current-window-configuration)))
    (unwind-protect
        (let ((noninteractive nil)
              (jcode-emacs-follow-output t))
          (delete-other-windows)
          (jcode-emacs-test-follow--show buffer)
          (jcode-emacs-test-follow--fill session)
          (jcode-emacs-test-follow--bottom (selected-window))
          (with-current-buffer buffer
            (jcode-emacs-render-user-message session "new bottom line"))
          (should (= (window-point (selected-window)) (point-max)))
          (should (>= (window-end (selected-window) t) (point-max))))
      (set-window-configuration config)
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-follow-history-pauses-and-resumes ()
  "A history window is not dragged; C-c j b returns and resumes follow."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-follow-history"))
         (session (jcode-emacs-test--ctx-session ctx))
         (buffer (jcode-emacs-test-follow--chat-buffer ctx))
         (config (current-window-configuration)))
    (unwind-protect
        (let ((noninteractive nil)
              (jcode-emacs-follow-output t))
          (delete-other-windows)
          (jcode-emacs-test-follow--show buffer)
          (jcode-emacs-test-follow--fill session)
          (jcode-emacs-test-follow--history (selected-window))
          (with-current-buffer buffer
            (jcode-emacs-render-follow-post-command))
          (should (window-parameter (selected-window)
                                    'jcode-emacs-follow-paused))
          (should (string-match-p "暂停跟随"
                                  (jcode-emacs-session-header-line session)))
          (let ((start (window-start (selected-window)))
                (point (window-point (selected-window))))
            (with-current-buffer buffer
              (jcode-emacs-render-user-message session "history must stay"))
            (should (= (window-start (selected-window)) start))
            (should (= (window-point (selected-window)) point)))
          (jcode-emacs-scroll-to-bottom (selected-window))
          (should-not (window-parameter (selected-window)
                                        'jcode-emacs-follow-paused))
          (should (= (window-point (selected-window)) (point-max)))
          (with-current-buffer buffer
            (jcode-emacs-render-user-message session "resume following"))
          (should (= (window-point (selected-window)) (point-max)))
          (should (>= (window-end (selected-window) t) (point-max))))
      (set-window-configuration config)
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-follow-two-windows-only-bottom ()
  "Only the window already at the bottom follows in a dual-window layout."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-follow-dual"))
         (session (jcode-emacs-test--ctx-session ctx))
         (buffer (jcode-emacs-test-follow--chat-buffer ctx))
         (config (current-window-configuration)))
    (unwind-protect
        (let ((noninteractive nil)
              (jcode-emacs-follow-output t))
          (delete-other-windows)
          (jcode-emacs-test-follow--show buffer)
          (jcode-emacs-test-follow--fill session)
          (let ((bottom (selected-window))
                (history (split-window)))
            (set-window-buffer history buffer)
            (jcode-emacs-test-follow--bottom bottom)
            (jcode-emacs-test-follow--history history)
            (set-window-parameter history 'jcode-emacs-follow-paused t)
            (let ((history-start (window-start history)))
              (with-current-buffer buffer
                (jcode-emacs-render-user-message session "only bottom follows"))
              (should (= (window-point bottom) (point-max)))
              (should (= (window-start history) history-start)))))
      (set-window-configuration config)
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-follow-isearch-region-and-disabled ()
  "isearch, active region and disabled follow never move the window."
  (let* ((ctx (jcode-emacs-test--new-session-ctx "s-follow-guards"))
         (session (jcode-emacs-test--ctx-session ctx))
         (buffer (jcode-emacs-test-follow--chat-buffer ctx))
         (config (current-window-configuration)))
    (unwind-protect
        (let ((noninteractive nil))
          (delete-other-windows)
          (jcode-emacs-test-follow--show buffer)
          (jcode-emacs-test-follow--fill session)
          (jcode-emacs-test-follow--bottom (selected-window))
          (let ((jcode-emacs-follow-output t)
                (isearch-mode t))
            (with-current-buffer buffer
              (jcode-emacs-render-user-message session "isearch must not follow"))
            (should-not (= (window-point (selected-window)) (point-max))))
          (jcode-emacs-test-follow--bottom (selected-window))
          (let ((jcode-emacs-follow-output t)
                (mark (point-min)))
            (with-current-buffer buffer
              (goto-char (point-min))
              (set-mark (point-min))
              (activate-mark)
              (jcode-emacs-render-user-message session "region must not follow"))
            (should-not (= (window-point (selected-window)) (point-max)))
            (deactivate-mark))
          (jcode-emacs-test-follow--bottom (selected-window))
          (let ((jcode-emacs-follow-output nil))
            (with-current-buffer buffer
              (jcode-emacs-render-user-message session "follow disabled"))
            (should-not (= (window-point (selected-window)) (point-max)))))
      (set-window-configuration config)
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-follow-command-binding ()
  "C-c j b is bound and listed in help; toggle-follow flips the option."
  (let ((old jcode-emacs-follow-output))
    (unwind-protect
        (progn
          (should (eq (lookup-key jcode-emacs-command-map (kbd "b"))
                      #'jcode-emacs-scroll-to-bottom))
          (with-current-buffer (jcode-emacs-help)
            (should (string-match-p "jcode-emacs-scroll-to-bottom"
                                    (buffer-string))))
          (setq jcode-emacs-follow-output t)
          (should-not (jcode-emacs-toggle-follow))
          (should-not jcode-emacs-follow-output)
          (should (jcode-emacs-toggle-follow))
          (should jcode-emacs-follow-output))
      (setq jcode-emacs-follow-output old))))

(provide 'jcode-emacs-test-follow)
;;; jcode-emacs-test-follow.el ends here
