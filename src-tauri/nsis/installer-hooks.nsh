; LANDrop NSIS installer hooks
; Adds Windows Firewall inbound rules so discovery and transfer work correctly.

!macro NSIS_HOOK_POSTINSTALL
  ; Refresh the program-specific rules on upgrade without adding duplicate entries.
  nsExec::ExecToLog 'netsh advfirewall firewall delete rule name="LANDrop Discovery (UDP)" program="$INSTDIR\LANDrop.exe"'
  nsExec::ExecToLog 'netsh advfirewall firewall delete rule name="LANDrop Transfer (TCP)" program="$INSTDIR\LANDrop.exe"'
  ; UDP 7777 — device discovery (broadcast fallback)
  nsExec::ExecToLog 'netsh advfirewall firewall add rule name="LANDrop Discovery (UDP)" \
    dir=in action=allow protocol=UDP localport=7777 program="$INSTDIR\LANDrop.exe" enable=yes profile=private,domain remoteip=localsubnet'

  ; TCP 7878 — file transfer
  nsExec::ExecToLog 'netsh advfirewall firewall add rule name="LANDrop Transfer (TCP)" \
    dir=in action=allow protocol=TCP localport=7878 program="$INSTDIR\LANDrop.exe" enable=yes profile=private,domain remoteip=localsubnet'
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  ; Remove firewall rules on uninstall
  nsExec::ExecToLog 'netsh advfirewall firewall delete rule name="LANDrop Discovery (UDP)"'
  nsExec::ExecToLog 'netsh advfirewall firewall delete rule name="LANDrop Transfer (TCP)"'
!macroend
