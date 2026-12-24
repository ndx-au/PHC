<?php
ob_start();
ini_set('session.use_cookies','0'); ini_set('session.cache_limiter',''); ini_set('session.use_strict_mode','1');
class StoredSession implements SessionHandlerInterface,SessionUpdateTimestampHandlerInterface,SessionIdInterface {
 public static array $store=[]; private int $sequence=0;
 public function open($path,$name):bool{return true;}
 public function close():bool{return true;}
 public function read($id):string{return self::$store[$id]??'';}
 public function write($id,$data):bool{self::$store[$id]=$data;return true;}
 public function destroy($id):bool{unset(self::$store[$id]);return true;}
 public function gc($lifetime):int|false{return 0;}
 public function validateId($id):bool{return isset(self::$store[$id]);}
 public function updateTimestamp($id,$data):bool{return true;}
 public function create_sid():string{return str_repeat('s',31).++$this->sequence;}
}
ini_set('session.name','COMPATSESSID');
ini_set('session.cookie_path','/compat');
ini_set('session.cookie_httponly','1');
echo session_name(), ':', ini_get('session.name'), ':', session_get_cookie_params()['path'], ':', (int)session_get_cookie_params()['httponly'], "\n";
session_set_save_handler(new StoredSession,false);
session_id(str_repeat('x',32));session_start();$first=session_id();echo (int)($first!==str_repeat('x',32)),':',(int)str_starts_with($first,'ssss'),"\n";
$_SESSION['value']=1;session_write_close();
session_id($first);session_start();echo (int)(session_id()===$first),':',$_SESSION['value'],"\n";
$_SESSION['value']=2;session_regenerate_id(true);$second=session_id();echo (int)($first!==$second),':',(int)!isset(StoredSession::$store[$first]),"\n";
session_write_close();session_id($second);session_start();echo $_SESSION['value'],"\n";
session_destroy();echo count(StoredSession::$store),"\n";

ob_end_flush();
