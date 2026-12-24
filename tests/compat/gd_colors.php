<?php
$i = imagecreatetruecolor(2,2);
echo imagecolorallocate($i, 18,52,86), "\n";
echo imagecolorallocatealpha($i, 255,255,255,127), "\n";
try { imagecolorallocate($i, -1,0,0); } catch (ValueError $e) { echo $e->getMessage(), "\n"; }
try { imagecolorallocatealpha($i, 0,0,0,128); } catch (ValueError $e) { echo $e->getMessage(), "\n"; }
try { imagecolorallocate(null, 0,0,0); } catch (TypeError $e) { echo $e->getMessage(), "\n"; }
