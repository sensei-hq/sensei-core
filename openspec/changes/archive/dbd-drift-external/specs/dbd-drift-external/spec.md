# dbd-drift-external

Function-body drift in dbd reconcile is owned and tracked in the
dbd repo: its diff compares tables and enums only, so a changed
function body never enters the plan or report even though apply
reapplies it. Core tracks the fix by pin bump, not by workaround.
