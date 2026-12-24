<?php
class OperationStream {
 public $context;
 public function mkdir($uri,$mode,$options):bool {echo 'mkdir:',decoct($mode),':',$options,"\n";return true;}
 public function rmdir($uri,$options):bool {echo 'rmdir:',$options,"\n";return true;}
 public function unlink($uri):bool {echo "unlink\n";return true;}
 public function rename($from,$to):bool {echo 'rename:',substr($to,strrpos($to,'/')+1),"\n";return true;}
 public function stream_metadata($uri,$option,$value):bool {echo 'metadata:',$option,':',json_encode($value),"\n";return true;}
}
stream_wrapper_register('ops',OperationStream::class);
var_dump(mkdir('ops://sample/directory',0700,true));
var_dump(chmod('ops://sample/file',0644));
var_dump(touch('ops://sample/file',123,456));
var_dump(rename('ops://sample/file','ops://sample/renamed'));
var_dump(unlink('ops://sample/renamed'),rmdir('ops://sample/directory'));
