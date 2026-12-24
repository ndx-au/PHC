<?php
class FourArgumentStream {
 public $context;
 private string $data=''; private int $pos=0;
 public function stream_open($path,$mode,$options,&$opened_path):bool {echo 'open:',func_num_args(),':',gettype($opened_path),"\n";$opened_path='/virtual/resolved';return true;}
 public function stream_write($data):int {$this->data.=$data;return strlen($data);}
 public function stream_read($count):string {$s=substr($this->data,$this->pos,$count);$this->pos+=strlen($s);return $s;}
 public function stream_tell():int {return $this->pos;}
 public function stream_eof():bool {return $this->pos>=strlen($this->data);}
 public function stream_seek($offset,$whence):bool {$this->pos=$offset;return true;}
 public function stream_stat():array {return [];}
}
stream_wrapper_register('fourargs',FourArgumentStream::class);
$f=fopen('fourargs://sample','w+');fwrite($f,'payload');rewind($f);echo fread($f,7),"\n";fclose($f);

foreach (['STREAM_USE_PATH','STREAM_IGNORE_URL','STREAM_REPORT_ERRORS','STREAM_MUST_SEEK',
 'STREAM_URL_STAT_LINK','STREAM_URL_STAT_QUIET','STREAM_MKDIR_RECURSIVE','STREAM_OPTION_BLOCKING',
 'STREAM_OPTION_READ_TIMEOUT','STREAM_BUFFER_NONE','STREAM_BUFFER_LINE','STREAM_BUFFER_FULL',
 'STREAM_CAST_AS_STREAM','STREAM_CAST_FOR_SELECT','STREAM_META_TOUCH','STREAM_META_ACCESS'] as $name) {
 echo $name, ':', constant($name), "\n";
}
